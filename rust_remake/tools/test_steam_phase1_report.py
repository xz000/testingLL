"""Verifier regression tests use synthetic evidence, never the real run directories."""
import contextlib, importlib.util, io, json, pathlib, tempfile, unittest
spec=importlib.util.spec_from_file_location("report",pathlib.Path(__file__).with_name("steam-phase1-report.py"))
report=importlib.util.module_from_spec(spec);spec.loader.exec_module(report)
class VerifyTests(unittest.TestCase):
    def fixture(self,root):
        ids=["10","20","30"]
        def save(path,value):path.write_text(json.dumps(value),encoding="utf-8")
        save(root/"manifest.json",dict(ids=ids,run_id="r",commit="c",exe_sha256="exe",dll_sha256="dll"))
        save(root/"controller.json",dict(error=""))
        for i,n in enumerate("ABC"):
            d=root/n;d.mkdir()
            save(d/"artifacts.json",dict(exe_sha256="exe",dll_sha256="dll"))
            save(d/"result.json",dict(status="PASS"))
            (d/"exit.txt").write_text("0")
            (d/"stderr.log").write_text("")
            rows=[]
            def emit(event,detail):rows.append(dict(run_id="r",node=n,app_id=908660,git_commit="c",mono_us=len(rows),event=event,detail=detail))
            emit("identity",dict(steam_id=ids[i],actual_app=908660))
            emit("roster_verified",dict(lobby_id="1",owner=ids[0],members="[10,20,30]"))
            for j,p in enumerate("ABC"):
                if j==i:continue
                for seq in range(100):
                    for event,kind,src,dst in [("send_accepted","PING",n,p),("receive","PING",p,n),("send_accepted","PONG",n,p),("receive","PONG",p,n)]:
                        emit(event,dict(kind=kind,sender=src,target=dst,seq=seq,peer_steam_id=ids[j]))
            emit("traffic_complete",dict())
            emit("lobby_leave",dict(lobby_id="1"))
            emit("result",dict(status="PASS"))
            (d/"events.jsonl").write_text("\n".join(json.dumps(r) for r in rows))
    def check(self,mutate,expected):
        with tempfile.TemporaryDirectory() as temp:
            root=pathlib.Path(temp);self.fixture(root);mutate(root)
            with contextlib.redirect_stdout(io.StringIO()):actual=report.verify(root)
            self.assertEqual(actual,expected)
    def test_complete_cross_node_evidence(self):self.check(lambda r:None,0)
    def test_missing_node_fails(self):self.check(lambda r:(r/"B/events.jsonl").unlink(),1)
    def test_nonzero_exit_fails(self):self.check(lambda r:(r/"C/exit.txt").write_text("1"),1)
    def test_nonzero_exit_keeps_link_evidence(self):
        with tempfile.TemporaryDirectory() as temp:
            root=pathlib.Path(temp);self.fixture(root)
            (root/"A/exit.txt").write_text("1")
            (root/"B/exit.txt").write_text("1")
            with contextlib.redirect_stdout(io.StringIO()):self.assertEqual(report.verify(root),1)
            result=json.loads((root/"report.json").read_text())
            self.assertEqual(result["nodes"]["B"]["exit_code"],1)
            self.assertEqual(result["nodes"]["B"]["last_event"]["event"],"result")
            self.assertEqual({x["direction"]:x["status"] for x in result["links"]}["B->C"],"PASS")
            self.assertEqual({x["direction"]:x["status"] for x in result["links"]}["C->B"],"PASS")
    def test_duplicate_sequence_fails(self):
        def mutate(r):
            p=r/"A/events.jsonl";p.write_text(p.read_text().replace('"seq": 99','"seq": 98'))
        self.check(mutate,1)
    def test_wrong_artifact_fails(self):self.check(lambda r:(r/"B/artifacts.json").write_text('{"exe_sha256":"bad","dll_sha256":"dll"}'),1)
    def test_controller_error_fails(self):self.check(lambda r:(r/"controller.json").write_text('{"error":"SCP failed"}'),1)
if __name__=="__main__":unittest.main()
