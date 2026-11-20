"""Independent per-sequence verifier. Never discard events because a worker failed."""
import collections
import hashlib
import json
import pathlib
import re
import struct
import sys


def fnv(data):
    value = 0xCBF29CE484222325
    for byte in data:
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def test_input(run, slot, sample):
    seed = fnv(run.encode()) & 0xFFFFFF
    x = ((slot + 1) << 56) | (seed << 24) | sample
    y = (sample * 1103515245 + 12345 + slot * 97) ^ seed
    return (b'\x01' + struct.pack('>qq', x, y) + b'\0' * 8).hex()


def canonical(seq, entries):
    data = b'LLF1' + struct.pack('<QI', seq, len(entries))
    for item in sorted(entries, key=lambda x: x['slot']):
        payload = bytes.fromhex(item['bytes'])
        data += struct.pack('<BI', item['slot'], len(payload)) + payload
    return data


def peer_id(text):
    match = re.fullmatch(r'Steam \{ id: (\d+), conn: None \}', text)
    return match.group(1) if match else None


def read_json(path):
    return json.loads(path.read_text(encoding='utf-8-sig'))


def analyze_repair(events, ids, mode):
    """Require the real receive -> ReqFrame -> cached resend -> apply chain."""
    errors=[]
    drops=[(n,r) for n in 'ABC' for r in events[n] if r.get('event')=='fault_drop']
    result={'mode':mode,'injections':len(drops),'errors':errors}
    def packets(node,event,kind,peer,seq=None):
        return [r for r in events[node] if r.get('event')==event
                and r['detail']['packet']['kind']==kind
                and peer_id(r['detail']['peer'])==peer
                and (seq is None or r['detail']['packet'].get('seq')==seq)]
    requests=packets('C','net_tx','ReqFrame',ids[0],200)
    result['reqframe_200_count']=len(requests)
    result['request_log_mono_us']=[r['mono_us'] for r in requests]
    result['request_intervals_us']=[b['mono_us']-a['mono_us'] for a,b in zip(requests,requests[1:])]
    result['sdk_direct_requests']=sum(r['detail'].get('sdk_direct',False) for r in requests)
    result['queued_requests']=sum(r['detail'].get('queued',False) for r in requests)
    result['sdk_call_windows_us']=[[r['detail'].get('sdk_call_window_start_us'),r['detail'].get('sdk_call_window_end_us')] for r in requests]
    # Direct SDK invocations occurred somewhere inside these measured, local
    # send_to windows. Bounds, not invented exact SDK-internal timestamps.
    result['sdk_inter_send_interval_bounds_us']=[
        [b['detail']['sdk_call_window_start_us']-a['detail']['sdk_call_window_end_us'],
         b['detail']['sdk_call_window_end_us']-a['detail']['sdk_call_window_start_us']]
        for a,b in zip(requests,requests[1:])
        if a['detail'].get('sdk_direct') and b['detail'].get('sdk_direct')]
    if mode=='none':
        if drops: errors.append('unexpected injection in control run')
        return result
    try:
        assert mode=='drop-c-200-once','unknown fault mode'
        for node in 'ABC':
            starts=[r for r in events[node] if r.get('event')=='start']
            assert len(starts)==1 and starts[0]['detail'].get('fault_mode')==mode,'node fault mode evidence'
        assert len(drops)==1 and drops[0][0]=='A','exactly one Host injection required'
        drop=drops[0][1]; detail=drop['detail']
        assert detail['packet']['kind']=='Frame' and detail['packet']['seq']==200 and peer_id(detail['peer'])==ids[2], 'wrong injection target'
        assert detail['sdk_called'] is False,'injected omission must not call SDK'
        host_requests=packets('A','net_rx','ReqFrame',ids[2],200)
        resends=packets('A','net_tx','Frame',ids[2],200)
        received=packets('C','net_rx','Frame',ids[0],200)
        higher=[r for r in packets('C','net_rx','Frame',ids[0]) if r['detail']['packet']['seq']>200]
        host_frames=[r for r in events['A'] if r.get('event')=='frame_applied' and r['detail']['seq']==200]
        b_frames=[r for r in events['B'] if r.get('event')=='frame_applied' and r['detail']['seq']==200]
        b_tx=packets('A','net_tx','Frame',ids[1],200)
        c_applied=[r for r in events['C'] if r.get('event')=='frame_applied' and r['detail']['seq']==200]
        assert host_frames and b_frames and b_tx and c_applied,'B normal delivery / authoritative application missing'
        assert higher and requests and host_requests and resends and received,'repair chain incomplete'
        assert higher[0]['mono_us']<=requests[0]['mono_us']<received[0]['mono_us']<=c_applied[0]['mono_us'], 'C must detect future frame before request and receive repair before applying'
        assert drop['mono_us']<host_requests[0]['mono_us']<=resends[0]['mono_us'],'Host repair must follow injection and real request'
        assert not any(r['mono_us']<host_requests[0]['mono_us'] for r in resends),'unsolicited resend before ReqFrame'
        authoritative=host_frames[0]['detail']['hash']
        assert detail['packet']['hash']==authoritative,'injected frame differs from Host cache content'
        assert all(r['detail']['packet']['hash']==authoritative for r in resends+received), 'repair differs from original frame'
        assert all(r['detail']['accepted'] for r in requests+resends+b_tx),'transport rejected repair traffic'
        result.update(host_received_requests=len(host_requests),host_resend_count=len(resends),c_received_repairs=len(received),
                      c_first_higher_seq=higher[0]['detail']['packet']['seq'],
                      c_gap_to_apply_us=c_applied[0]['mono_us']-higher[0]['mono_us'],
                      c_request_to_receive_us=received[0]['mono_us']-requests[0]['mono_us'],
                      c_request_to_apply_us=c_applied[0]['mono_us']-requests[0]['mono_us'],
                      host_request_to_resend_us=resends[0]['mono_us']-host_requests[0]['mono_us'],
                      host_drop_to_resend_us=resends[0]['mono_us']-drop['mono_us'],
                      timeline_local_us={
                          'A':{'drop':drop['mono_us'],'request_rx':[r['mono_us'] for r in host_requests],'resend_tx':[r['mono_us'] for r in resends]},
                          'B':{'apply_200':b_frames[0]['mono_us']},
                          'C':{'first_higher_rx':higher[0]['mono_us'],'req_tx':[r['mono_us'] for r in requests],'repair_rx':[r['mono_us'] for r in received],'apply_200':c_applied[0]['mono_us']}})
        if result['request_intervals_us']:
            result['request_intervals_below_250ms']=sum(x<250000 for x in result['request_intervals_us'])
        # Every resend must be causally preceded by its corresponding request;
        # duplicate replies are allowed but duplicate application is not.
        assert len(resends)==len(host_requests),'Host request/resend count mismatch'
        assert all(a['mono_us']<=b['mono_us'] for a,b in zip(host_requests,resends)),'resend before matching Host receive'
    except (AssertionError,KeyError,IndexError,TypeError) as exc:
        errors.append(str(exc))
    return result


def analyze(root):
    root = pathlib.Path(root)
    meta = read_json(root / 'manifest.json')
    run, ids, target = meta['run_id'], list(map(str, meta['ids'])), meta['target_frames']
    protocol_errors, control_errors, warnings = [], [], []
    events, nodes, frames, submissions = {}, {}, {}, {}
    for slot, node in enumerate('ABC'):
        rows, missing = [], []
        try:
            lines = (root / node / 'events.jsonl').read_text(encoding='utf-8-sig').splitlines()
            for line_no, line in enumerate(lines, 1):
                try:
                    rows.append(json.loads(line))
                except ValueError:
                    missing.append(f'malformed JSONL line {line_no}')
        except OSError as exc:
            missing.append(str(exc))
        events[node] = rows
        by_kind = collections.defaultdict(list)
        for row in rows:
            by_kind[row.get('event')].append(row)
        exit_code = None
        try:
            exit_code = int((root / node / 'exit.txt').read_text().strip())
        except (OSError, ValueError):
            missing.append('exit.txt')
        if exit_code != 0:
            control_errors.append(f'{node}: process exit {exit_code}')
        for name in ('console.log', 'stderr.log', 'result.json', 'artifacts.json'):
            if not (root / node / name).exists():
                missing.append(name)
        try:
            result = read_json(root / node / 'result.json')
            if result.get('status') != 'PASS':
                control_errors.append(f'{node}: process result {result}')
        except (OSError, ValueError, AttributeError) as exc:
            missing.append(f'result: {exc}')
        for kind in ('result', 'lobby_leave'):
            if len(by_kind[kind]) != 1:
                missing.append(f'{kind} event missing/duplicate')
        try:
            artifact = read_json(root / node / 'artifacts.json')
            if any(artifact.get(k) != meta[k] for k in ('exe_sha256', 'dll_sha256')):
                control_errors.append(f'{node}: binary hash mismatch')
            if artifact.get('app_id') != '908660' or artifact.get('prior_test_processes'):
                control_errors.append(f'{node}: AppID/residual process mismatch')
        except (OSError, ValueError, KeyError) as exc:
            missing.append(f'artifacts: {exc}')
        if missing:
            control_errors.append(f'{node}: incomplete artifacts: {missing}')
        nodes[node] = {'exit_code': exit_code, 'last_event': rows[-1] if rows else None,
                       'log_incomplete': bool(missing), 'missing': missing}
        errors = []
        try:
            assert rows, 'no events'
            assert all(r['run_id'] == run and r['node'] == node and r['app_id'] == 908660 and r['git_commit'] == meta['commit'] for r in rows), 'log identity'
            assert all(a['mono_us'] <= b['mono_us'] for a, b in zip(rows, rows[1:])), 'monotonic clock'
            identity = by_kind['identity']
            assert len(identity) == 1, 'identity event missing/duplicate'
            identity = identity[0]['detail']
            assert identity['steam_id'] == ids[slot] and identity['slot'] == slot and identity['actual_app'] == 908660 and identity['host_steam_id'] == ids[0], 'identity/slot/host mismatch'
            assert identity['expected_ids'] == ids and identity['role'] == ('host' if slot == 0 else 'client'), 'expected identities/role mismatch'
            if meta.get('auth_mode') in ('auth-prewarm','auth-gate-only'):
                if meta['auth_mode'] == 'auth-prewarm':
                    assert len(by_kind['authentication_init_attempt']) == len(by_kind['authentication_init_result']) == 1, 'one explicit Auth initialization required'
                else:
                    assert not by_kind['authentication_init_attempt'] and not by_kind['authentication_init_result'], 'gate-only explicitly initialized Auth'
                preflight=by_kind['authentication_preflight_result']
                assert len(preflight)==1 and preflight[0]['detail'].get('status')=='PASS', 'Authentication preflight did not pass'
                assert any(r['detail'].get('returned_raw')==100 and r['mono_us']<=preflight[0]['mono_us'] for r in by_kind['authentication_status']), 'Authentication Current evidence missing'
                assert by_kind['armed'] and preflight[0]['mono_us'] < by_kind['armed'][0]['mono_us'], 'Authentication preflight after ARM'
                assert all(preflight[0]['mono_us'] < r['mono_us'] for kind in ('lobby_create','lobby_join','lobby_enter') for r in by_kind[kind]), 'Lobby before Authentication preflight'
            elif meta.get('auth_mode') == 'observe-only':
                assert not by_kind['authentication_init_attempt'], 'observe-only explicitly initialized Auth'
            roster = by_kind['roster_verified']
            assert len(roster) == 1 and roster[0]['detail']['owner'] == ids[0] and sorted(roster[0]['detail']['members']) == sorted(ids), 'lobby roster'
            assert roster[0]['detail']['slot_ids'] == [{'slot': i, 'steam_id': sid} for i, sid in enumerate(ids)], 'slot map'
            assert len(by_kind['armed']) == len(by_kind['go']) == 1, 'ARM/GO evidence'
            assert rows.index(by_kind['armed'][0]) < rows.index(by_kind['go'][0]), 'GO before ARM'
            assert by_kind['armed'][0]['detail']['receive_loop_active'], 'receive readiness'
            assert all(r['mono_us'] >= by_kind['go'][0]['mono_us'] for r in by_kind['net_tx']), 'transmit before GO'
            assert len(by_kind['lockstep_complete']) == 1 and by_kind['lockstep_complete'][0]['detail']['frames'] == target, 'completion evidence'
            assert not by_kind['phase_timeout'], 'frame progress timeout'
            for drain in by_kind['diagnostic_drain']:
                # A failed RELEASE/SCP after all frames are applied is a control
                # failure. It cannot invalidate the already completed frames.
                cleanup_only = (drain['detail']['reason'] in ('controller_stop', 'global_timeout')
                                and drain['mono_us'] >= by_kind['lockstep_complete'][0]['mono_us'])
                if cleanup_only:
                    control_errors.append(f'{node}: cleanup after protocol completion: {drain["detail"]["reason"]}')
                else:
                    raise AssertionError('protocol failure before completion')
            assert not any(not r['detail']['accepted'] for r in by_kind['net_tx']), 'transport send error'
        except (KeyError, IndexError, AssertionError, TypeError) as exc:
            errors.append(str(exc))
        sent = {}
        for row in by_kind['input_submitted']:
            detail = row['detail']
            try:
                sample, payload = detail['sample'], detail['bytes']
                assert detail['slot'] == slot and sample == len(sent), 'input slot/sample order'
                assert payload == test_input(run, slot, sample), 'input generator mismatch'
                sent[sample] = payload
            except (KeyError, AssertionError, TypeError) as exc:
                errors.append(str(exc))
        submissions[node] = sent
        actual, duplicates = {}, []
        # Validate every logged application, including duplicate/out-of-range seq.
        expected_seq = 0
        for row in by_kind['frame_applied']:
            detail = row['detail']
            try:
                seq = detail['seq']
                assert type(seq) is int and 0 <= seq < target, 'seq range'
                if seq in actual:
                    duplicates.append(seq)
                assert seq == expected_seq and detail['application_count'] == 1, f'application order/count at {seq}, expected {expected_seq}'
                assert detail['role'] == ('host' if slot == 0 else 'client'), 'application role'
                assert [x['slot'] for x in detail['entries']] == [0, 1, 2], f'frame slots seq={seq}'
                raw = canonical(seq, detail['entries'])
                assert detail['hash'] == f'{fnv(raw):016x}', f'local content hash seq={seq}'
                actual[seq] = dict(detail, application_mono_us=row['mono_us'])
                expected_seq += 1
            except (KeyError, ValueError, TypeError, AssertionError) as exc:
                errors.append(str(exc))
        frames[node] = actual
        absent = sorted(set(range(target)) - actual.keys())
        if absent:
            errors.append(f'missing {len(absent)} frames; first={absent[:10]}')
        nodes[node].update(frames=len(actual), highest_contiguous_seq=expected_seq-1,
                           duplicates=duplicates, missing_frame_count=len(absent), missing_frame_first=absent[:10],
                           repair_requests=[r['detail'] for r in by_kind['repair_requests']],
                           callback_stats=by_kind['callback_stats'][-1]['detail'] if by_kind['callback_stats'] else None,
                           protocol_errors=errors, arm_us=by_kind['armed'][0]['mono_us'] if by_kind['armed'] else None,
                           go_us=by_kind['go'][0]['mono_us'] if by_kind['go'] else None,
                           first_tx_us=by_kind['net_tx'][0]['mono_us'] if by_kind['net_tx'] else None)
        protocol_errors.extend(f'{node}: {error}' for error in errors)
        stderr_path = root / node / 'stderr.log'
        if stderr_path.exists():
            stderr = stderr_path.read_text(encoding='utf-8-sig', errors='replace')
            nodes[node]['sdk_lock_warning_count'] = stderr.count('!IsLocked()')
            if '!IsLocked()' in stderr:
                warnings.append(f'{node}: !IsLocked() x{stderr.count("!IsLocked()")} (raw stderr retained)')
        failures = [r for r in by_kind['p2p_callback'] if 'failed ' in r['detail']['message']]
        nodes[node]['session_failures'] = failures
    # Compare normalized contents, not remote hash claims or only the final seq.
    mismatches = []
    for seq in range(target):
        if all(seq in frames[n] for n in 'ABC'):
            values = [canonical(seq, frames[n][seq]['entries']) for n in 'ABC']
            if values[0] != values[1] or values[0] != values[2]:
                mismatches.append(seq)
    if mismatches:
        protocol_errors.append(f'cross-node frame mismatch {mismatches[:10]}')
    sampling = {}
    for node in 'ABC':
        last = [-1] * 3
        used = [set(), set(), set()]
        host_rx = collections.defaultdict(dict)
        client_rx = {}
        for row in events[node]:
            if row.get('event') != 'net_rx':
                continue
            detail = row['detail']; packet = detail['packet']; sid = peer_id(detail['peer'])
            if packet['kind'] == 'Input' and node == 'A' and 1 <= packet['slot'] <= 2 and sid == ids[packet['slot']]:
                host_rx[packet['slot']].setdefault(packet['input_bytes'], row['mono_us'])
            if packet['kind'] == 'Frame' and sid == ids[0]:
                client_rx.setdefault((packet['seq'], packet['hash']), row['mono_us'])
        for seq, frame in sorted(frames[node].items()):
            if node != 'A' and client_rx.get((seq, frame['hash']), float('inf')) > frame['application_mono_us']:
                protocol_errors.append(f'{node}: frame {seq} lacks actual current-Host receive evidence')
                break
            for entry in frame['entries']:
                slot, payload = entry['slot'], entry['bytes']
                try:
                    data = bytes.fromhex(payload)
                    sample = int.from_bytes(data[1:9], 'big') & 0xFFFFFF
                    assert submissions['ABC'[slot]].get(sample) == payload, 'no originating input submission'
                    if node == 'A' and slot:
                        assert host_rx[slot].get(payload, float('inf')) <= frame['application_mono_us'], 'no authenticated Host input receive before application'
                    assert sample >= last[slot], 'input sample regressed'
                    last[slot] = sample; used[slot].add(sample)
                except (AssertionError, ValueError) as exc:
                    protocol_errors.append(f'{node}: seq={seq} slot={slot}: {exc}')
        sampling[node] = {str(slot): {'distinct_inputs': len(used[slot]), 'last_sample': last[slot]} for slot in range(3)}
        if target >= 60 and any(len(x) < 10 for x in used):
            protocol_errors.append(f'{node}: insufficient varying inputs')
    try:
        lobbies = [next(r['detail']['lobby_id'] for r in events[n] if r['event'] == 'roster_verified') for n in 'ABC']
        if len(set(lobbies)) != 1:
            protocol_errors.append('nodes entered different lobbies')
    except (KeyError, StopIteration):
        protocol_errors.append('missing common lobby evidence')
    try:
        controller = read_json(root / 'controller.json')
        if controller.get('error'):
            control_errors.append(controller['error'])
    except (OSError, ValueError) as exc:
        control_errors.append(f'controller: {exc}')
    repair=analyze_repair(events,ids,meta.get('fault_mode','none'))
    protocol_errors.extend('repair: '+error for error in repair['errors'])
    protocol = 'FAIL' if protocol_errors else 'PASS'
    control = 'FAIL' if control_errors else 'PASS'
    auth_failures = {n:[r for r in events[n] if r.get('event') == 'authentication_preflight_result'
                        and r.get('detail',{}).get('status') == 'FAIL'] for n in 'ABC'}
    preflight_only = (meta.get('auth_mode') in ('auth-prewarm','auth-gate-only') and any(auth_failures.values())
                      and all(not any(r.get('event') in ('go','net_tx','frame_applied') for r in events[n]) for n in 'ABC'))
    if preflight_only:
        return {'run_id':run,'target_frames':target,'status':'FAIL','lockstep_status':'NOT_RUN',
                'authentication_preflight_status':'FAIL','failure_category':'authentication_preflight',
                'automation_status':control,'protocol_errors':[], 'not_executed_lockstep_checks':protocol_errors,
                'authentication_preflight_failures':auth_failures,'automation_errors':control_errors,
                'nodes':nodes,'mismatch_count':len(mismatches),'mismatch_first':mismatches[:10],
                'input_sampling':sampling,'warnings':warnings,'repair_experiment':repair,
                'reporter_sha256':hashlib.sha256(pathlib.Path(__file__).read_bytes()).hexdigest()}
    return {'run_id':run, 'target_frames':target, 'reporter_sha256':hashlib.sha256(pathlib.Path(__file__).read_bytes()).hexdigest(),
            'status':'PASS' if protocol == control == 'PASS' else 'FAIL',
            'lockstep_status':protocol, 'automation_status':control, 'protocol_errors':protocol_errors,
            'automation_errors':control_errors, 'nodes':nodes, 'mismatch_count':len(mismatches),
            'mismatch_first':mismatches[:10], 'input_sampling':sampling, 'warnings':warnings,'repair_experiment':repair}


if __name__ == '__main__':
    root = pathlib.Path(sys.argv[1])
    result = analyze(root)
    (root / 'report.json').write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding='utf-8')
    print(json.dumps({k:result[k] for k in ('run_id','target_frames','status','lockstep_status','automation_status','mismatch_count','protocol_errors','automation_errors')}, ensure_ascii=False))
    sys.exit(result['status'] != 'PASS')
