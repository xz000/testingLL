"""Strict cross-node verifier. Missing evidence is failure; no third-party packages."""
import json, pathlib, sys
def verify(root):
    root=pathlib.Path(root); meta=json.loads((root/"manifest.json").read_text(encoding="utf-8-sig"))
    errors=[]; warnings=[]; events={}; links=[]; nodes={}
    ids=meta["ids"]; run=meta["run_id"]
    try:
        controller=json.loads((root/"controller.json").read_text(encoding="utf-8-sig"))
        if controller["error"]: errors.append("controller: "+controller["error"])
    except (OSError,ValueError,KeyError) as e: errors.append(f"controller evidence: {e}")
    for node in "ABC":
        rows=[]; missing=[]; exit_code=None
        try:
            for line in (root/node/"events.jsonl").read_text(encoding="utf-8-sig").splitlines():
                try: rows.append(json.loads(line))
                except ValueError as e: missing.append(f"malformed JSONL: {e}")
        except OSError as e: missing.append(f"events.jsonl: {e}")
        events[node]=rows
        try: exit_code=int((root/node/"exit.txt").read_text(encoding="utf-8-sig").strip())
        except (OSError,ValueError) as e: missing.append(f"exit.txt: {e}")
        for required in ("identity","roster_verified","traffic_complete","lobby_leave","result"):
            if not any(r.get("event")==required for r in rows): missing.append("event: "+required)
        nodes[node]={"exit_code":exit_code,"last_event":rows[-1] if rows else None,"log_incomplete":bool(missing),"missing":missing}
        try:
            assert not missing, "; ".join(missing)
            assert rows and all(r["run_id"]==run and r["node"]==node and r["app_id"]==908660 and r["git_commit"]==meta["commit"] for r in rows),"log identity"
            assert all(a["mono_us"]<=b["mono_us"] for a,b in zip(rows,rows[1:])),"monotonic timestamp"
            assert exit_code==0,f"worker exit {exit_code}"
            artifact=json.loads((root/node/"artifacts.json").read_text(encoding="utf-8-sig"))
            assert artifact["exe_sha256"]==meta["exe_sha256"] and artifact["dll_sha256"]==meta["dll_sha256"],"artifact mismatch"
            result=json.loads((root/node/"result.json").read_text(encoding="utf-8-sig"))
            assert result["status"]=="PASS",result
            assert [r for r in rows if r["event"]=="result"][-1]["detail"]["status"]=="PASS","event result"
            identity=[r["detail"] for r in rows if r["event"]=="identity"]
            assert len(identity)==1 and identity[0]["steam_id"]==ids["ABC".index(node)] and identity[0]["actual_app"]==908660,"Steam identity"
            assert len([r for r in rows if r["event"]=="roster_verified"])==1,"roster evidence"
            roster=next(r["detail"] for r in rows if r["event"]=="roster_verified")
            assert roster["owner"]==ids[0] and sorted(map(str,json.loads(roster["members"])))==sorted(ids),"roster mismatch"
            assert len([r for r in rows if r["event"]=="traffic_complete"])==1,"traffic summary"
            assert len([r for r in rows if r["event"]=="lobby_leave"])==1,"leave evidence"
            assert not any(r["event"]=="reject" for r in rows),"rejected traffic"
        except (OSError,ValueError,KeyError,IndexError,AssertionError) as e:
            errors.append(f"{node}: {e}")
        path=root/node/"stderr.log"
        if path.exists():
            stderr=path.read_text(encoding="utf-8-sig",errors="replace")
            for text in ("Assertion Failed","!IsLocked()","Invalid pipe handle"):
                if text in stderr: warnings.append(f"{node}: SDK {text}")
    try:
        lobbies=[next(r["detail"]["lobby_id"] for r in events[n] if r["event"]=="roster_verified") for n in "ABC"]
        assert len(set(lobbies))==1,"different lobbies"
    except (StopIteration,AssertionError) as e:errors.append(f"lobby: {e}")
    for a in "ABC":
        for b in "ABC":
            if a==b:continue
            ok=True
            for node,event,kind,src,dst in [(a,"send_accepted","PING",a,b),(b,"receive","PING",a,b),(b,"send_accepted","PONG",b,a),(a,"receive","PONG",b,a)]:
                rows=[r["detail"] for r in events[node] if r["event"]==event and r["detail"].get("kind")==kind and r["detail"].get("sender")==src and r["detail"].get("target")==dst]
                if sorted(r["seq"] for r in rows)!=list(range(100)):ok=False
                peer=dst if event=="send_accepted" else src
                if any(r["peer_steam_id"]!=ids["ABC".index(peer)] for r in rows):ok=False
            links.append({"direction":a+"->"+b,"status":"PASS" if ok else "FAIL","expected_exchanges":100})
            if not ok:errors.append(a+"->"+b+": missing, duplicate or misattributed exchange")
    report={"run_id":run,"status":"FAIL" if errors else "PASS","scope":"Lobby and reliable P2P only","errors":errors,"warnings":warnings,"nodes":nodes,"links":links,
            "metrics":{n:[r["detail"] for r in events[n] if r["event"]=="traffic_complete"] for n in "ABC"}}
    (root/"report.json").write_text(json.dumps(report,indent=2),encoding="utf-8")
    print(json.dumps(report,indent=2));return 1 if errors else 0
if __name__=="__main__":sys.exit(verify(sys.argv[1]))
