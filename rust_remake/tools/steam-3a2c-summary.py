"""Summarize existing 3A-2C evidence without replacing original test reports."""
import json, hashlib, collections
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
BASE=ROOT/'target/steam-lockstep-3a2c'
def load(p):return json.loads(p.read_text(encoding='utf-8-sig'))
def rows(p):return [json.loads(s) for s in p.read_text(encoding='utf-8-sig').splitlines() if s.strip()]
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest().upper()
def changes(es,key):
 out=[];previous=object()
 for e in es:
  value=key(e)
  if value!=previous:out.append(e);previous=value
 return out
all_runs=[];checks=[]
for root in sorted(BASE.glob('lockstep-*')):
 if not (root/'report.json').exists():continue
 report=load(root/'report.json');manifest=load(root/'manifest.json');nodes={}
 for n in 'ABC':
  es=rows(root/n/'events.jsonl');by=collections.defaultdict(list)
  for e in es:by[e['event']].append(e)
  captures=rows(root/n/'output-capture.jsonl');art=load(root/n/'artifacts.json')
  debug=by['steam_network_debug'];peers={}
  for peer in manifest['ids']:
   ss=[e for e in by['p2p_connection_sample'] if e['detail']['peer_steam_id']==peer]
   if not ss:continue
   rt=[e['detail']['realtime'] for e in ss if e['detail'].get('realtime')]
   peers[peer]=dict(states=changes(ss,lambda e:e['detail']['state']),
       queue_max={k:max((r[k] for r in rt),default=None) for k in ['pending_reliable','sent_unacked_reliable','queue_time_us']})
  go=next((e['mono_us'] for e in by['go']),None)
  tx_before_go=[e for e in by['net_tx'] if go is None or e['mono_us']<go]
  nodes[n]=dict(frames=report['nodes'][n]['frames'],exit_code=int((root/n/'exit.txt').read_text()),artifacts=art,
   worker_events=rows(root/n/'worker-events.jsonl'),
   arm=by['armed'],go=by['go'],first_tx=next(iter(by['net_tx']),None),first_rx=next(iter(by['net_rx']),None),
   tx_before_go=tx_before_go,callback_stats=by['callback_stats'][-1] if by['callback_stats'] else None,
   debug_queue_stats=by['network_debug_queue_stats'][-1] if by['network_debug_queue_stats'] else None,
   debug_events=debug,relay_changes=changes(by['relay_status'],lambda e:tuple(e['detail'][k] for k in ['availability_raw','network_config_raw','any_relay_raw','ping_measurement_in_progress','ping_location_available','debug_message'])),
   relay_stage_samples=[e for e in by['relay_status'] if e['detail']['stage']!='periodic_including_diagnostic_window'],
   session_request_accept=[e for e in by['p2p_callback'] if e['detail']['message'].startswith(('request ','accept '))],
   session_failed=by['p2p_session_failed_detail'],peers=peers,backend_events=by['steam_backend'],
   logged_on_values=dict(collections.Counter(str(e['detail']['logged_on']) for e in by['steam_backend_status'])),
   assertion_counts_by_stream=dict(collections.Counter(e['stream'] for e in captures if 'Assertion Failed' in e['line'])),
   ack_assertions=[e for e in captures if 'Expecting' in e['line'] and 'acks!' in e['line']],
   phase_timeout=by['phase_timeout'],diagnostic_drain=by['diagnostic_drain'],result=by['result'])
  missing=[f for f in ['events.jsonl','console.log','stderr.log','output-capture.jsonl','artifacts.json','result.json','exit.txt','worker-events.jsonl'] if not (root/n/f).exists()]
  checks.append(dict(run_id=root.name,node=n,missing=missing,hash_match=art['exe_sha256']==manifest['exe_sha256'] and art['dll_sha256']==manifest['dll_sha256'],
   app_id=art['app_id'],prior_processes=art['prior_test_processes'],mono_backtracks=sum(es[i]['mono_us']<es[i-1]['mono_us'] for i in range(1,len(es))),
   raw_frame_records=len(by['frame_applied']),debug_records=len(debug),tx_before_go=len(tx_before_go)))
 source_checks={f:sha(root/'executed-sources'/f)==h for f,h in manifest['source_sha256'].items()}
 run=dict(run_id=root.name,fault_mode=manifest['fault_mode'],exe_sha256=manifest['exe_sha256'],dll_sha256=manifest['dll_sha256'],
   status=report['status'],lockstep_status=report['lockstep_status'],automation_status=report['automation_status'],
   repair=report['repair_experiment'],source_snapshot_checks=source_checks,nodes=nodes,
   controller_events=rows(root/'controller-events.jsonl'),controller=load(root/'controller.json'))
 (root/'diagnostics-summary.json').write_text(json.dumps(run,ensure_ascii=False,indent=2),encoding='utf-8');all_runs.append(run)
 print(root.name,run['status'],[nodes[n]['frames'] for n in 'ABC'],[nodes[n]['debug_queue_stats']['detail'] for n in 'ABC'])
baseline=load(BASE/'baseline-sha256.json')
protected=['net/src/lockstep.rs','net/src/proto.rs','net-steam/src/transport_steam.rs','net-steam/src/session.rs','net-steam/src/steam_diagnostics.rs','Cargo.lock','net-steam/Cargo.toml']
integrity=dict(nodes=checks,unchanged_protected_sources={f:sha(ROOT/f).lower()==baseline[f].lower() for f in protected},
 baseline_review_zip_sha256=sha(ROOT/'testingLL-steam-lockstep-3A2B-review.zip'),
 source_snapshots_complete=all(all(r['source_snapshot_checks'].values()) for r in all_runs),
 note='Original report.json verdicts retained. Summary is diagnostic analysis only. B-C sessions observed but no B-C traffic introduced.')
(BASE/'summary.json').write_text(json.dumps(dict(runs=all_runs),ensure_ascii=False,indent=2),encoding='utf-8')
(BASE/'integrity-check.json').write_text(json.dumps(integrity,ensure_ascii=False,indent=2),encoding='utf-8')
