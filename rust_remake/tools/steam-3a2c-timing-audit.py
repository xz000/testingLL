"""Read-only historical timing extraction. Does not regenerate test verdicts.

Only the explicitly selected current-thread continuation is read for tool metadata.
No credentials, other conversations, or user-directory discovery are accessed.
"""
import json
from argparse import ArgumentParser
from pathlib import Path
from datetime import datetime, timedelta

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'target/steam-lockstep-3a2c'
IDS = ['115624-6d74aab5', '115821-6f8d9a90', '120119-b09162bf',
       '120612-8066d14d', '120725-d817b01d', '121155-8d063412', '095755-cfa6dfc1']
parser = ArgumentParser(description=__doc__)
parser.add_argument('--session-log', type=Path, help='Optional Codex session JSONL for tool timing metadata.')
SESSION = parser.parse_args().session_log
def load(p): return json.loads(p.read_text(encoding='utf-8-sig'))
def rows(p):
    if not p.exists(): return []
    return [json.loads(s) for s in p.read_text(encoding='utf-8-sig').splitlines() if s.strip()]
def iso(s): return datetime.fromisoformat(s.replace('Z', '+00:00'))

runs = {}
for suffix in IDS:
    run = 'lockstep-20261118T' + suffix
    base = ROOT / 'target' / ('steam-lockstep-3a2' if suffix.startswith('095755') else 'steam-lockstep-3a2b') / run
    meta = load(base/'manifest.json')
    ctrl = rows(base/'controller-events.jsonl')
    result = dict(source=str(base.relative_to(ROOT)), manifest=meta,
                  controller_events=ctrl, nodes={},
                  missing={'approval_request_utc': 'unavailable', 'approval_response_utc': 'unavailable',
                           'historical_worker_process_start_utc': 'unavailable; Rust start is not Worker start',
                           'controller_OS_process_start_utc': 'unavailable; manifest UTC is after entry'})
    for n in 'ABC':
        es = rows(base/n/'events.jsonl')
        names = {'start','identity','steam_initialized','callback_loop_active','lobby_create','lobby_join',
                 'lobby_enter','lobby_roster','lobby_members','armed','go','p2p_callback','p2p_state',
                 'p2p_session_failed_detail','steam_backend','phase_timeout','diagnostic_drain',
                 'controller_stop','lobby_leave','result','lockstep_complete'}
        selected = [e for e in es if e['event'] in names]
        selected = [e for e in selected if e['event'] != 'p2p_callback'
                    or e['detail']['message'].startswith(('request ', 'accept ', 'failed '))]
        # Retain all roster-like events even when historical names differ.
        selected += [e for e in es if e['event'] not in names and any(k in e['event'] for k in ('roster','member'))]
        first_tx = next((e for e in es if e['event']=='net_tx'), None)
        if first_tx: selected.append(first_tx)
        selected.sort(key=lambda e: e['mono_us'])
        result['nodes'][n] = dict(timeline=selected, first_transport_tx=first_tx,
            first_transport_rx=next((e for e in es if e['event']=='net_rx'),None),
            last_callback_stats=next((e for e in reversed(es) if e['event']=='callback_stats'),None),
            semantics='Node mono_us is local Rust Instant. net_tx row is after call; SDK window bounds are in detail. GO is file observation, not network file-arrival time. p2p_callback is callback-pump observation.')
    runs[run] = result

launches=[]; completions=[]; policies=[]; approval_events=[]
if SESSION is not None and SESSION.is_file():
    for r in rows(SESSION):
        ts=r.get('timestamp','')
        if not ('2026-11-18T09:45' <= ts <= '2026-11-18T12:16:59Z'): continue
        p=r.get('payload',{})
        if r.get('type')=='turn_context':
            policies.append(dict(timestamp=ts, approval_policy=p.get('approval_policy')))
        if r.get('type')=='response_item' and p.get('type') in ('custom_tool_call','function_call'):
            raw=p.get('input',p.get('arguments',''))
            if 'steam-phase1.ps1' in raw and '-Rounds 1' in raw and '-OutputRoot target/steam-lockstep-3a2' in raw:
                launches.append(dict(timestamp=ts,call_id=p.get('call_id'),source='Codex response_item tool invocation; not OS process start'))
        if r.get('type')=='event_msg':
            typ=p.get('type','')
            if any(s in typ.lower() for s in ('approval','permission')):
                approval_events.append(dict(timestamp=ts,type=typ))
            item=p.get('item',{})
            if typ=='item_completed' and item.get('type')=='CommandExecution':
                output=item.get('aggregated_output','')
                matching=[rid for rid in runs if rid in output]
                command=' '.join(item.get('command',[]))
                if matching and 'steam-phase1.ps1' in command and '-OutputRoot target/steam-lockstep-3a2' in command:
                    dur=item.get('duration',{})
                    secs=dur.get('secs',0)+dur.get('nanos',0)/1e9
                    completions.append(dict(timestamp=ts,run_ids=matching,exit_code=item.get('exit_code'),duration_s=secs,
                        estimated_execution_start_utc=(iso(ts)-timedelta(seconds=secs)).isoformat(),
                        source='Codex item_completed; completion timestamp minus duration is an estimate, not approval time'))

artifact=dict(runs=runs, codex=dict(source=str(SESSION) if SESSION is not None else None, tool_invocations=launches,
    command_completions=completions,observed_turn_contexts=policies,explicit_approval_event_metadata=approval_events,
    exact_approval_times='unavailable; absence of recorded approval events is not proof of absence of UI waits'),
    cross_machine_rule='Never subtract wall clocks on different PCs to infer one-way latency')
OUT.mkdir(parents=True,exist_ok=True)
(OUT/'historical-timing-audit.json').write_text(json.dumps(artifact,ensure_ascii=False,indent=2),encoding='utf-8')
print(json.dumps(dict(runs=len(runs),invocations=len(launches),completions=len(completions),approval_metadata=approval_events),ensure_ascii=False))
