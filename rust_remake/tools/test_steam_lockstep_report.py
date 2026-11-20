import importlib.util
import json
import pathlib
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('report', pathlib.Path(__file__).with_name('steam-lockstep-report.py'))
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class ReportTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        self.meta = dict(run_id='fixture', ids=['100','200','300'], commit='dirty-test', target_frames=2,
                         exe_sha256='EXE', dll_sha256='DLL')
        self.write('manifest.json', self.meta)
        self.write('controller.json', {'error':''})
        self.rows = {}
        for slot, node in enumerate('ABC'):
            (self.root/node).mkdir()
            self.write(f'{node}/artifacts.json',dict(exe_sha256='EXE',dll_sha256='DLL',app_id='908660',prior_test_processes=[]))
            self.write(f'{node}/result.json',{'status':'PASS'})
            for name in ('console.log','stderr.log'):
                (self.root/node/name).write_text('')
            (self.root/node/'exit.txt').write_text('0')
            rows = []
            def event(kind, detail):
                rows.append(dict(run_id='fixture',node=node,git_commit='dirty-test',app_id=908660,
                                 mono_us=len(rows),event=kind,detail=detail))
            event('identity',dict(steam_id=self.meta['ids'][slot],slot=slot,actual_app=908660,host_steam_id='100',expected_ids=self.meta['ids'],role='host' if slot==0 else 'client'))
            event('roster_verified',dict(lobby_id='999',owner='100',members=self.meta['ids'],slot_ids=[dict(slot=i,steam_id=sid) for i,sid in enumerate(self.meta['ids'])]))
            event('armed',dict(receive_loop_active=True))
            event('go',{})
            for seq in range(2):
                event('input_submitted',dict(slot=slot,sample=seq,bytes=report.test_input('fixture',slot,seq)))
                entries=[dict(slot=i,bytes=report.test_input('fixture',i,seq)) for i in range(3)]
                digest=f'{report.fnv(report.canonical(seq,entries)):016x}'
                if slot==0:
                    for client in (1,2):
                        event('net_rx',dict(peer=f'Steam {{ id: {self.meta["ids"][client]}, conn: None }}',packet=dict(kind='Input',slot=client,input_bytes=entries[client]['bytes'])))
                else:
                    event('net_rx',dict(peer='Steam { id: 100, conn: None }',packet=dict(kind='Frame',seq=seq,hash=digest)))
                event('frame_applied',dict(seq=seq,entries=entries,hash=digest,application_count=1,role='host' if slot==0 else 'client'))
            event('lockstep_complete',dict(frames=2))
            event('lobby_leave',dict(lobby_id='999'))
            event('result',dict(status='PASS'))
            self.rows[node]=rows
        self.flush()

    def write(self, name, value):
        (self.root/name).write_text(json.dumps(value),encoding='utf-8')

    def flush(self):
        for node,rows in self.rows.items():
            (self.root/node/'events.jsonl').write_text('\n'.join(map(json.dumps,rows)),encoding='utf-8')

    def check_fail(self, text):
        self.flush()
        result=report.analyze(self.root)
        self.assertEqual(result['lockstep_status'],'FAIL')
        self.assertTrue(any(text in error for error in result['protocol_errors']),result['protocol_errors'])

    def test_success(self):
        self.assertEqual(report.analyze(self.root)['status'],'PASS')

    def test_auth_preflight_fail_is_not_a_lockstep_failure(self):
        self.meta['auth_mode']='auth-prewarm';self.write('manifest.json',self.meta)
        for node in 'ABC':
            self.rows[node]=[r for r in self.rows[node] if r['event']=='identity']
            self.rows[node].append(dict(self.rows[node][0],mono_us=1,event='authentication_preflight_result',detail={'status':'FAIL'}))
            (self.root/node/'exit.txt').write_text('1')
            self.write(f'{node}/result.json',{'status':'FAIL','reason':'authentication_preflight'})
        self.flush();result=report.analyze(self.root)
        self.assertEqual(result['status'],'FAIL');self.assertEqual(result['lockstep_status'],'NOT_RUN')
        self.assertEqual(result['failure_category'],'authentication_preflight')
        self.assertEqual(result['nodes']['A']['frames'],0)

    def test_auth_failure_cannot_hide_a_started_lockstep_test(self):
        self.meta['auth_mode']='auth-prewarm';self.write('manifest.json',self.meta)
        self.rows['A'].append(dict(self.rows['A'][-1],event='authentication_preflight_result',detail={'status':'FAIL'}))
        self.rows['B']=[r for r in self.rows['B'] if not(r['event']=='frame_applied' and r['detail']['seq']==1)]
        self.flush();self.assertEqual(report.analyze(self.root)['lockstep_status'],'FAIL')

    def test_success_with_auth_mode_keeps_full_frame_validation(self):
        self.meta['auth_mode']='auth-prewarm';self.write('manifest.json',self.meta)
        for node in 'ABC':
            extra=[('authentication_init_attempt',{}),('authentication_init_result',{}),
                   ('authentication_status',{'returned_raw':100}),('authentication_preflight_result',{'status':'PASS'})]
            self.rows[node][1:1]=[dict(self.rows[node][0],event=k,detail=v) for k,v in extra]
            for i,row in enumerate(self.rows[node]):row['mono_us']=i
        self.flush()
        self.assertEqual(report.analyze(self.root)['lockstep_status'],'PASS')

    def test_prewarm_requires_actual_current_evidence(self):
        self.meta['auth_mode']='auth-prewarm';self.write('manifest.json',self.meta)
        self.assertEqual(report.analyze(self.root)['lockstep_status'],'FAIL')

    def gate_fixture(self):
        self.meta['auth_mode']='auth-gate-only';self.write('manifest.json',self.meta)
        for node in 'ABC':
            self.rows[node][1:1]=[
                dict(self.rows[node][0],event='authentication_status',detail={'returned_raw':100}),
                dict(self.rows[node][0],event='authentication_preflight_result',detail={'status':'PASS'})]
            for i,row in enumerate(self.rows[node]):row['mono_us']=i
        self.flush()

    def test_gate_only_success_without_explicit_init(self):
        self.gate_fixture()
        self.assertEqual(report.analyze(self.root)['status'],'PASS')

    def test_gate_only_rejects_either_explicit_init_event(self):
        for kind in ('authentication_init_attempt','authentication_init_result'):
            with self.subTest(kind=kind):
                self.gate_fixture()
                row=dict(self.rows['A'][-1],event=kind,detail={})
                self.rows['A'].append(row)
                self.check_fail('gate-only explicitly initialized Auth')
                self.rows['A'].pop()

    def test_gate_only_callback_alone_does_not_satisfy_query_gate(self):
        self.gate_fixture()
        for node in 'ABC':
            row=next(r for r in self.rows[node] if r['event']=='authentication_status')
            row['event']='authentication_callback';row['detail']={'availability_raw':100}
        self.check_fail('Authentication Current evidence missing')

    def test_gate_only_attempting_is_not_ready(self):
        self.gate_fixture()
        for node in 'ABC':
            next(r for r in self.rows[node] if r['event']=='authentication_status')['detail']['returned_raw']=3
        self.check_fail('Authentication Current evidence missing')

    def test_gate_only_preserves_full_frame_validation(self):
        self.gate_fixture()
        self.rows['C']=[r for r in self.rows['C'] if not(r['event']=='frame_applied' and r['detail']['seq']==1)]
        self.check_fail('missing 1 frames')

    def test_gate_only_preflight_failure_is_not_run(self):
        self.meta['auth_mode']='auth-gate-only';self.write('manifest.json',self.meta)
        for node in 'ABC':
            self.rows[node]=[r for r in self.rows[node] if r['event']=='identity']
            self.rows[node].append(dict(self.rows[node][0],mono_us=90000000,event='authentication_preflight_result',detail={'status':'FAIL','reason':'not Current within 90s'}))
            (self.root/node/'exit.txt').write_text('1')
            self.write(f'{node}/result.json',{'status':'FAIL'})
        self.flush();result=report.analyze(self.root)
        self.assertEqual(result['status'],'FAIL');self.assertEqual(result['lockstep_status'],'NOT_RUN')
        self.assertEqual(result['failure_category'],'authentication_preflight')

    def test_gate_only_rejects_lobby_before_current(self):
        self.gate_fixture()
        self.rows['A'].insert(1,dict(self.rows['A'][0],event='lobby_create',detail={}))
        self.check_fail('Lobby before Authentication preflight')

    def test_nonzero_exit_preserves_completed_frames(self):
        (self.root/'B/exit.txt').write_text('1')
        result=report.analyze(self.root)
        self.assertEqual(result['status'],'FAIL')
        self.assertEqual(result['automation_status'],'FAIL')
        self.assertEqual(result['lockstep_status'],'PASS')
        self.assertEqual(result['nodes']['B']['frames'],2)

    def test_duplicate_application(self):
        frame=next(r for r in self.rows['B'] if r['event']=='frame_applied')
        self.rows['B'].insert(self.rows['B'].index(frame)+1,dict(frame))
        self.check_fail('application order/count')

    def test_missing_frame(self):
        self.rows['C']=[r for r in self.rows['C'] if not(r['event']=='frame_applied' and r['detail']['seq']==1)]
        self.check_fail('missing 1 frames')

    def test_forged_hash(self):
        next(r for r in self.rows['B'] if r['event']=='frame_applied')['detail']['hash']='0000000000000000'
        self.check_fail('local content hash')

    def test_different_contents_even_with_recomputed_hash(self):
        detail=next(r for r in self.rows['B'] if r['event']=='frame_applied')['detail']
        detail['entries'][0]['bytes']=report.test_input('fixture',0,1)
        detail['hash']=f'{report.fnv(report.canonical(0,detail["entries"])):016x}'
        self.check_fail('cross-node frame mismatch')

    def test_wrong_actual_host(self):
        for r in self.rows['B']:
            if r['event']=='net_rx': r['detail']['peer']='Steam { id: 300, conn: None }'
        self.check_fail('actual current-Host')

    def test_wrong_input_origin(self):
        for r in self.rows['A']:
            if r['event']=='net_rx': r['detail']['peer']='Steam { id: 999, conn: None }'
        self.check_fail('authenticated Host input')

    def test_scp_failure_keeps_protocol_pass(self):
        self.write('controller.json',{'error':'missing B/console.log'})
        result=report.analyze(self.root)
        self.assertEqual(result['lockstep_status'],'PASS')
        self.assertEqual(result['automation_status'],'FAIL')

    def test_truncated_log_preserves_frames(self):
        with (self.root/'B/events.jsonl').open('a') as stream: stream.write('\n{"broken":')
        result=report.analyze(self.root)
        self.assertEqual(result['nodes']['B']['frames'],2)
        self.assertTrue(result['nodes']['B']['log_incomplete'])
        self.assertEqual(result['status'],'FAIL')

    def test_release_failure_after_complete_is_control_failure(self):
        rows=self.rows['B']
        rows[-2:-2]=[dict(rows[-1],mono_us=rows[-2]['mono_us'],event='diagnostic_drain',detail=dict(reason='controller_stop'))]
        self.flush()
        result=report.analyze(self.root)
        self.assertEqual(result['lockstep_status'],'PASS')
        self.assertEqual(result['automation_status'],'FAIL')
        self.assertEqual(result['nodes']['B']['frames'],2)

    def test_failure_before_completion_is_protocol_failure(self):
        rows=self.rows['B']
        go=next(r for r in rows if r['event']=='go')
        rows.insert(rows.index(go)+1,dict(go,event='diagnostic_drain',detail=dict(reason='controller_stop')))
        self.check_fail('protocol failure before completion')

    def test_empty_result_is_control_failure(self):
        (self.root/'B/result.json').write_text('')
        result=report.analyze(self.root)
        self.assertEqual(result['automation_status'],'FAIL')
        self.assertEqual(result['nodes']['B']['frames'],2)

    def test_receive_after_application_does_not_authorize_frame(self):
        row=next(r for r in self.rows['B'] if r['event']=='net_rx')
        row['mono_us']=99999
        self.check_fail('actual current-Host')


class RepairTests(unittest.TestCase):
    def fixture(self):
        def row(event,mono,peer=None,kind=None,seq=200,**detail):
            if peer is not None: detail.update(peer=f'Steam {{ id: {peer}, conn: None }}',packet=dict(kind=kind,seq=seq,hash='content'))
            return dict(event=event,mono_us=mono,detail=detail)
        events={n:[row('start',0,fault_mode='drop-c-200-once')] for n in 'ABC'}
        events['A'] += [row('fault_drop',10,'300','Frame',sdk_called=False),
                        row('frame_applied',11,seq=200,**{'hash':'content'}),
                        row('net_tx',12,'200','Frame',accepted=True),
                        row('net_rx',50,'300','ReqFrame'),
                        row('net_tx',51,'300','Frame',accepted=True)]
        # frame_applied carries seq in detail, not in the packet helper.
        events['A'][2]['detail']['seq']=200
        events['B'] += [row('frame_applied',33,hash='content')]
        events['B'][1]['detail']['seq']=200
        events['C'] += [row('net_rx',20,'100','Frame',seq=201),
                        row('net_tx',21,'100','ReqFrame',accepted=True,sdk_direct=True,queued=False,sdk_call_window_start_us=20,sdk_call_window_end_us=21),
                        row('net_rx',70,'100','Frame'),
                        row('frame_applied',71,hash='content')]
        events['C'][-1]['detail']['seq']=200
        return events

    def test_real_chain_and_local_latency(self):
        result=report.analyze_repair(self.fixture(),['100','200','300'],'drop-c-200-once')
        self.assertEqual(result['errors'],[])
        self.assertEqual(result['host_resend_count'],1)
        self.assertEqual(result['c_request_to_apply_us'],50)

    def test_missing_injection_cannot_pass(self):
        events=self.fixture(); events['A']=[r for r in events['A'] if r['event']!='fault_drop']
        self.assertTrue(report.analyze_repair(events,['100','200','300'],'drop-c-200-once')['errors'])

    def test_drop_must_not_claim_sdk_call(self):
        events=self.fixture(); events['A'][1]['detail']['sdk_called']=True
        self.assertTrue(report.analyze_repair(events,['100','200','300'],'drop-c-200-once')['errors'])

    def test_missing_host_request_cannot_pass(self):
        events=self.fixture(); events['A']=[r for r in events['A'] if r['event']!='net_rx']
        self.assertTrue(report.analyze_repair(events,['100','200','300'],'drop-c-200-once')['errors'])

    def test_changed_cached_reply_cannot_pass(self):
        events=self.fixture(); events['A'][-1]['detail']['packet']['hash']='changed'
        self.assertTrue(report.analyze_repair(events,['100','200','300'],'drop-c-200-once')['errors'])

    def test_no_future_frame_cannot_pass(self):
        events=self.fixture(); events['C'][1]['detail']['packet']['seq']=199
        self.assertTrue(report.analyze_repair(events,['100','200','300'],'drop-c-200-once')['errors'])

    def test_control_must_not_inject(self):
        self.assertTrue(report.analyze_repair(self.fixture(),['100','200','300'],'none')['errors'])

    def test_repeated_request_intervals_use_local_sdk_windows(self):
        import copy
        events=self.fixture()
        second=copy.deepcopy(events['C'][2]); second['mono_us']=31
        second['detail'].update(sdk_call_window_start_us=30,sdk_call_window_end_us=31)
        events['C'].insert(3,second)
        for row,at in [(events['A'][-2],60),(events['A'][-1],61)]:
            extra=copy.deepcopy(row); extra['mono_us']=at; events['A'].append(extra)
        result=report.analyze_repair(events,['100','200','300'],'drop-c-200-once')
        self.assertEqual(result['errors'],[])
        self.assertEqual(result['request_intervals_us'],[10])
        self.assertEqual(result['sdk_inter_send_interval_bounds_us'],[[9,11]])
        self.assertEqual(result['host_resend_count'],2)


if __name__=='__main__': unittest.main()
