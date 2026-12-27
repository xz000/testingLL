"""Offline handoff and recovery checks. No Steam or saved match required."""
from pathlib import Path
import runpy
import struct
import tempfile
import unittest


report = runpy.run_path(str(Path(__file__).with_name("steam-unified-report.py")))
verify = report["verify_handoff"]


class HandoffTests(unittest.TestCase):
    def test_fixed_schedule_must_agree_with_opening_and_local_draw(self):
        verify_schedule = report["verify_schedule"]
        opening = b"CBO2" + bytes(16) + bytes([3]) + bytes(32) + b"5|2|5|10"
        verify_schedule(opening, 2, ["2"], ["true"])
        for bad in [(opening, 3, ["3"], ["false"]), (opening, 2, [], ["true"]),
                    (opening, 2, ["2"], ["false"]), (opening, 2, ["2"], ["true", "true"]),
                    (opening[:-6], 2, ["2"], ["true"])]:
            with self.assertRaises(ValueError):
                verify_schedule(*bad)

    def test_terminal_notice_is_exact_last_frame_not_a_result_claim(self):
        check = report["verify_final_notice"]
        opening = bytes(45)+struct.pack(">Q",123)+b"v|1|5"
        raw = struct.pack("<QQB",1,1,3)
        pkt = struct.pack(">BQH",4,1,3)
        for i in range(3):
            raw += struct.pack("<BIB",i,1,i+20)
            pkt += struct.pack(">BHB",i,1,i+20)
        trace = [(bytes(22)+opening, b""), (raw,struct.pack("<I",3)+b"end")]
        notice = b"CBEND\x01"+struct.pack(">QQQ",123,0xb9b0697c75919ae0,0xa5b81c8c11cb0e6d)+pkt
        check(trace,notice,123)
        for pos in [0,13,21,29,30,38,len(notice)-1]:
            with self.assertRaises(ValueError):
                check(trace,notice[:pos]+bytes([notice[pos]^1])+notice[pos+1:],123)
        for bad in [b"", notice[:-1], notice+b"x"]:
            with self.assertRaises(ValueError):
                check(trace,bad,123)
        with self.assertRaises(ValueError):
            check(trace,notice,124)

    def test_terminal_must_match_local_last_state_role_cursor_and_release_window(self):
        check = report["verify_terminal"]
        trace = [(bytes(22)+b"start", b""), (struct.pack("<QQ",1,1),bytes(4)+b"end")]
        data = struct.pack(">4sQQH",b"CBU1",2,1,5)+b"startend"
        events = [dict(event=k, value=v) for k,v in
                  [("complete","2"), ("terminal_received","2"), ("release","1")]]
        check(data, trace, events, False)
        for pos in [0,11,19,22,len(data)-1]:
            with self.assertRaises(ValueError):
                check(data[:pos]+bytes([data[pos]^1])+data[pos+1:], trace, events, False)
        for bad in [events[:1]+events[2:], events[::-1], events+events[1:2]]:
            with self.assertRaises(ValueError):
                check(data, trace, bad, False)
        with self.assertRaises(ValueError):
            check(data, trace, events, True)
        events[1]["event"] = "terminal_published"
        check(data, trace, events, True)

    terminals = [1500, 3250, 5000]
    orders = [[None] * 5 + [(2100, 6, 6, 0)]]

    def test_deploy_failure_is_not_a_game_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "manifest.json").write_text(
                '{"run_id":"offline","ids":[100,300,200],"example":"steam_unified","app_id":908660,"target_frames":6000}')
            (root / "controller.json").write_text('{"launch_attempts":[],"error":"SCP C failed"}')
            result = report["evaluate"](root)
            self.assertFalse(result["passed"])
            self.assertIsNone(result["frames_equal"])
            self.assertEqual(result["match_status"], "NOT_RUN")
            self.assertEqual(result["control_errors"], ["SCP C failed"])
            (root / "B").mkdir()
            (root / "B" / "pid.txt").write_text("101")
            result = report["evaluate"](root)
            self.assertNotIn("match_status", result)
            self.assertIn("worker evidence contradicts empty launch list", result["control_errors"])

    def records(self, node, seq):
        events = [("handoff_next_seq", seq)]
        if node == "A":
            events.append(("owner_requested", 300))
        events.append(("verified_successor", 300))
        if node == "B":
            events.extend([("takeover_emitted", seq), ("new_host_frame", seq)])
        else:
            events.extend([("takeover_received", seq), ("new_client_frame", seq)])
        return [dict(us=i * 100, event=name, value=str(value)) for i, (name, value) in enumerate(events)]

    def test_both_boundaries_and_all_roles(self):
        for third_shop, seq in [(False, 2101), (True, 3251)]:
            for node in "ABC":
                result = verify(self.records(node, seq), node, 300, self.terminals, self.orders, third_shop)
                self.assertEqual(result["role"], "host" if node == "B" else "client")
                self.assertEqual(result["local_wait_us"], 400 if node == "A" else 300)

    def test_three_transfers_check_outgoing_owner_and_first_frame_each_time(self):
        ids = [100, 300, 200]  # physical order differs from slot order
        check = report["verify_chain"]
        for node in "ABC":
            rows = []
            for old, new, seq, steam_id in [("A","B",2101,300), ("B","C",3251,200), ("C","A",3851,100)]:
                role = "A" if node == old else "B" if node == new else "C"
                for row in self.records(role, seq):
                    row["us"] += seq * 1000
                    if row["event"] in ("owner_requested", "verified_successor"):
                        row["value"] = str(steam_id)
                    rows.append(row)
            result = check(rows, node, ids, self.terminals, self.orders)
            self.assertEqual([x["next_seq"] for x in result], [2101, 3251, 3851])
            self.assertEqual([x["role"] for x in result].count("host"), 1)
            for bad in [rows[:-1], rows + [rows[-1]],
                        [e for e in rows if e["event"] != "owner_requested"]]:
                with self.assertRaises(ValueError):
                    check(bad, node, ids, self.terminals, self.orders)

    def test_wrong_role_and_missing_duplicate_or_late_proposal(self):
        rows = self.records("C", 2101)
        for invalid in [self.records("B", 2101), rows[:-1], rows + [rows[2]],
                        rows[:2] + rows[:1:-1], self.records("C", 3251)]:
            with self.assertRaises(ValueError):
                verify(invalid, "C", 300, self.terminals, self.orders, False)

    def test_wrong_owner_or_wrong_tick_or_clock_reversal(self):
        for i, key, value in [(1, "value", "100"), (3, "value", "3252"), (2, "us", 10)]:
            rows = self.records("B", 3251)
            rows[i][key] = value
            with self.assertRaises(ValueError):
                verify(rows, "B", 300, self.terminals, self.orders, True)

    def test_late_upgrade_must_be_in_the_last_old_shop_tick_even_for_third_shop(self):
        for seq in (2099, 2101):
            with self.assertRaises(ValueError):
                verify(self.records("A", 3251), "A", 300, self.terminals,
                       [[None] * 5 + [(seq, 6, 6, 0)]], True)


class ReturnTests(unittest.TestCase):
    def test_two_absent_slots_need_separate_recoveries_and_their_own_input(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            order = [[None] * 5 + [(2100, 6, 6, 0)]]
            nodes = {"B": dict(terminals=[1500, 2323], promoted_seq=2101,
                               a_rejoined=2320, c_rejoined=2310, orders=order)}
            for n, leave, resume in (("A", 2101, 2320), ("C", 1981, 2310)):
                nodes[n] = dict(gap=(leave, resume), next_seq=2324, frames=2324-resume+leave, orders=order)
                (root/n).mkdir()
                (root/n/"recovered.bin").write_bytes(
                    struct.pack(">4sQQH", b"CBU1", resume, 2281, 5) + b"start" + struct.pack("<I", resume-1))
            def frame(tick, a=2321, c=2311):
                raw = bytes(17)
                for slot, at, x in [(0, a, 1500), (1, c, -1500)]:
                    data = struct.pack(">cIBqq", b"B", 2, 1, x << 32, 0) + bytes(8) if tick == at else bytes(9)
                    raw += struct.pack("<BI", slot, len(data)) + data
                return raw, bytes(4) + struct.pack("<I", tick)
            frames = {s: frame(s) for s in range(2281, 2323)}
            frames[0] = (bytes(22) + b"start", b"")
            def check():
                report["verify_absent"](root, nodes, {"B": frames})
            check()
            self.assertEqual([nodes[n]["first_resumed_move"] for n in "AC"], [2321, 2311])
            frames[2300] = frame(2300, c=2300)
            with self.assertRaisesRegex(ValueError, "slot one moved before return"):
                check()
            frames[2300] = frame(2300)
            frames[2311] = frame(2311, c=None)
            with self.assertRaisesRegex(ValueError, "missing slot one"):
                check()
            frames[2311] = frame(2311)
            nodes["B"]["a_rejoined"] += 1
            with self.assertRaisesRegex(ValueError, "wrong host rejoin"):
                check()
            nodes["B"]["a_rejoined"] -= 1
            (root/"C"/"recovered.bin").write_bytes((root/"A"/"recovered.bin").read_bytes())
            with self.assertRaisesRegex(ValueError, "wrong recovery cursor"):
                check()

    def test_returning_original_owner_must_follow_successor_and_move_in_slot_zero(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "A").mkdir()
            (root / "A" / "recovered.bin").write_bytes(
                struct.pack(">4sQQH", b"CBU1", 2320, 2281, 5) + b"startstate")
            def frame(action):
                return bytes(18) + struct.pack("<I", len(action)) + action, bytes(4) + b"state"
            move = frame(struct.pack(">cIBqq", b"B", 2, 1, 1500 << 32, 0) + bytes(8))
            idle = frame(bytes(9))
            frames = {s: idle for s in range(2281, 2323)}
            frames[0] = (bytes(22) + b"start", b"")
            order = [[None] * 5 + [(2100, 6, 6, 0)]]
            nodes = {
                "B": dict(terminals=[1500, 2323], host_left=2195, host_rejoined=2320, orders=order),
                "A": dict(gap=(2191, 2320), next_seq=2324, frames=2195, orders=order),
            }
            def check():
                report["verify_return"](root, nodes, {"B": frames}, True, "B", "A")
            with self.assertRaisesRegex(ValueError, "missing slot zero"):
                check()
            frames[2321] = move
            frames[2318] = move
            with self.assertRaisesRegex(ValueError, "before return"):
                check()
            frames[2318] = idle
            check()
            self.assertEqual(nodes["A"]["first_resumed_move"], 2321)

    def test_return_after_physics_requires_observed_cutoff_and_exact_resume_state(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "C").mkdir()
            path = root / "C" / "recovered.bin"
            raw = struct.pack(">4sQQH", b"CBU1", 2320, 2281, 5) + b"startstate"
            path.write_bytes(raw)
            traces = {"A": {0: (bytes(22) + b"start", b""), 2319: (b"", bytes(4) + b"state")}}
            order = [[None] * 5 + [(2100, 6, 6, 0)]]
            nodes = {
                "A": dict(terminals=[1500, 3250, 5000], host_left=2195, host_rejoined=2320, orders=order),
                "C": dict(gap=(2191, 2320), next_seq=5001, frames=4872, orders=order),
            }
            check = report["verify_return"]
            check(root, nodes, traces, after_cutoff=True)
            self.assertEqual(nodes["C"]["confirmed_restored_state_after_seq"], 2319)
            with self.assertRaises(ValueError):
                check(root, nodes, traces, after_cutoff=False)
            nodes["C"]["orders"] = [[None] * 5 + [(2099, 6, 6, 0)]]
            with self.assertRaises(ValueError):
                check(root, nodes, traces, after_cutoff=True)
            nodes["C"]["orders"] = order
            path.write_bytes(raw[:-1] + b"x")
            with self.assertRaises(ValueError):
                check(root, nodes, traces, after_cutoff=True)


class CutoffLossTests(unittest.TestCase):
    def test_two_branches_and_recovered_state_must_all_match(self):
        opening = b"CBO2" + struct.pack(">QQBQQQ",900,7,3,100,200,300) + b"match"
        def record(seq, buy=False, movement=False, mover=1):
            inputs = [opening] if not seq else [bytes(9)] * 3
            if buy:
                inputs[1] = struct.pack(">cBIII", b"S",6,1,0,0)
            if movement:
                inputs[mover] = b"B\0\0\0\1\1" + bytes(24)
            header = struct.pack("<QQB",seq,480,len(inputs))
            for i, payload in enumerate(inputs):
                header += struct.pack("<BI",i,len(payload)) + payload
            return header + struct.pack("<IHB",3,seq,buy)
        prefix = b"".join(record(n) for n in range(299))
        a = prefix + record(299,buy=True)
        tail = [record(n,movement=n==530) for n in range(299,600)]
        b = prefix + b"".join(tail)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "C").mkdir()
            (root / "B").mkdir()
            path = root / "C" / "recovered.bin"
            for resume in (299, 300, 345):
                c = a + b"".join(tail[resume-299:])
                def read(node,data,owner="B"):
                    return report["parse"](data,900,[100,200,300],{"frames":0},loss=(node,1,resume,owner))
                traces = {node:read(node,data) for node,data in zip("ABC",(a,b,c))}
                binary = struct.pack(">4sQQH", b"CBU1",resume,480,len(opening)) + opening
                binary += struct.pack("<HB",resume-1,False)
                path.write_bytes(binary)
                check = report["verify_loss"]
                check(root,traces,resume)
                # B hosted the lost purchase after an earlier transfer. A missed it.
                swapped = {node:report["parse"](data,900,[100,200,300],{"frames":0},
                           loss=(node,1,resume,"A"),departing="B")
                           for node,data in zip("ABC",(b,a,c))}
                check(root,swapped,resume,owner="A",departing="B")
                with self.assertRaises(ValueError):
                    check(root,swapped,resume,owner="B",departing="B")
                with self.assertRaises(ValueError):
                    check(root,swapped,resume)
                owner_path = root / "B" / "recovered.bin"
                owner_path.write_bytes(struct.pack(">4sQQH", b"CBU1",299,480,len(opening)) + opening
                                       + struct.pack("<HB",298,False))
                check(root,traces,resume,"B",True)
                for node,index in [("A",299),("B",150),("C",299),("C",-1)]:
                    corrupted = list(traces[node])
                    corrupted[index] = (b"bad",b"bad")
                    with self.assertRaises(ValueError):
                        check(root,{**traces,node:corrupted},resume)
                with self.assertRaises(ValueError):
                    read("C",c + record(599))
                with self.assertRaises(ValueError):
                    read("B",a + b"".join(tail[1:]))
                path.write_bytes(binary[:-1]+b"X")
                with self.assertRaises(ValueError):
                    check(root,traces,resume)
                if resume >= 300:
                    # C holds the original purchase and is elected. B skips
                    # over the missing frame by restoring C's later snapshot.
                    tail_c = [record(n,movement=n==530,mover=2) for n in range(300,600)]
                    ahead = a + b"".join(tail_c)
                    behind = prefix + b"".join(tail_c[resume-300:])
                    held = {node:read(node,data,"C") for node,data in zip("ABC",(a,behind,ahead))}
                    path.write_bytes(struct.pack(">4sQQH", b"CBU1",300,480,len(opening)) + opening
                                     + struct.pack("<HB",299,True))
                    owner_path.write_bytes(binary[:-1]+bytes([int(resume==300)]))
                    check(root,held,resume,"C",True)
                    with self.assertRaises(ValueError):
                        check(root,held,resume,"B",True)
                    path.write_bytes(path.read_bytes()[:-1] + b"x")
                    with self.assertRaises(ValueError):
                        check(root,held,resume,"C",True)


class SettlementTests(unittest.TestCase):
    def test_check_actual_states_on_both_sides_of_independent_settlement(self):
        self.verify_branch(69, False)

    def test_replaced_world_before_on_or_after_award(self):
        for lag in [0,1,69]:
            with self.subTest(lag=lag):
                self.verify_branch(lag, True)

    def verify_branch(self, lag, rollback):
        cut, battle = report["SETTLEMENT"], report["NEXT_BATTLE"]
        resume = cut + lag
        players = [100, 200, 300]
        opening = b"CBO2" + struct.pack(">QQBQQQ", 900,7,3,*players)
        move = lambda x: struct.pack(">cIBqq", b"B",1,1,x << 32,0) + bytes(8)

        def record(n, node):
            inputs = [opening] if not n else [bytes(9)]*3
            old_world = rollback and node != "B" and n == cut
            if old_world:
                inputs[0] = move(1500)
            if 480 <= n <= cut and not (n == cut and node == "B"):
                inputs[2] = move(1500)
                if n >= 1400:
                    inputs[1] = move(-1500)
            if n == cut+1:
                inputs[2] = struct.pack(">cBIII", b"S",6,2,0,0)
            if n >= battle+25:
                inputs[1] = struct.pack(">cIB", b"B",2,1)+bytes(24)
            header = struct.pack("<QQB", n,480 if n < cut else battle,len(inputs))
            for i, payload in enumerate(inputs):
                header += struct.pack("<BI",i,len(payload)) + payload
            return header + struct.pack("<IH", 2,65535 if old_world else n)

        traces = {}
        for node in "ABC":
            gap = (cut+1,resume) if node == "C" else None
            if gap:
                raw = b"".join(record(n,"A") for n in range(cut+1))
                raw += b"".join(record(n,"B") for n in range(resume,battle+120))
            else:
                raw = b"".join(record(n,node) for n in range(cut+1 if node=="A" else battle+120))
            traces[node] = report["parse"](raw,900,players,{"frames":0},[cut],gap,
                                           settlement=(node,2),rollback=rollback)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "C").mkdir()
            path = root / "C" / "recovered.bin"
            cursor = 480 if resume == cut else battle
            data = struct.pack(">4sQQH", b"CBU1",resume,cursor,len(opening))+opening+struct.pack("<H",resume-1)
            path.write_bytes(data)
            check = report["verify_settlement"]
            check(root,traces,resume,rollback)
            for node,seq in [("B",cut),("A",cut-1),("C",cut),("C",resume),("C",battle)]:
                bad = {k: v.copy() for k,v in traces.items()}
                state = traces["A"][-1][1] if rollback and node=="B" else b"other state"
                bad[node][seq] = (bad[node][seq][0], state)
                with self.assertRaises(ValueError):
                    check(root,bad,resume,rollback)
            path.write_bytes(data[:-1]+b"x")
            with self.assertRaises(ValueError):
                check(root,traces,resume,rollback)


if __name__ == "__main__":
    unittest.main()
