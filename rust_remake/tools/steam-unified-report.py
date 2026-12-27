"""Compare actual slot inputs and World + Meta at every tick through the final frame."""
import hashlib
import json
from pathlib import Path
import struct
import sys


def load(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


SETTLEMENT = 2438
NEXT_BATTLE = SETTLEMENT + 1 + 600 + 180


def verify_schedule(opening, planned, observed, draw):
    # CBO2 includes the lobby, seed, counted roster and 8-byte match ID before the rules.
    require(planned in (2, 3) and opening[:4] == b"CBO2" and len(opening) > 20, "missing schedule")
    rules = opening[21 + opening[20] * 8 + 8:].split(b"|")
    require(len(rules) > 2 and rules[1] == str(planned).encode(), "wrong opening schedule")
    require(observed == [str(planned)], "wrong applied schedule")
    require(draw == [str(planned == 2).lower()], "wrong draw verdict")


def parse(data, lobby, players, result, terminals=(), gap=None, loss=None, settlement=None, rollback=False, final_loss=False, rounds=3, departing="A"):
    pos = 0

    def take(n):
        nonlocal pos
        end = pos + n
        require(end <= len(data), f"truncated after {result['frames']} frames")
        part = data[pos:end]
        pos = end
        return part

    def word():
        return int.from_bytes(take(4), "little")

    frames = []
    orders = [[], [], []]
    moved = set()
    starts = [480] + [s + 1 + 600 + 180 for s in terminals[:-1]]
    end = terminals[-1] + 1 if terminals else 600
    if settlement:
        node, successor_slot = settlement
        require(list(terminals) == [SETTLEMENT], "wrong settlement frame")
        starts.append(NEXT_BATTLE)
        end = SETTLEMENT + 1 if node == "A" or final_loss else NEXT_BATTLE + 120
    elif terminals:
        require(len(terminals) == rounds and all(t > b for t, b in zip(terminals, starts)) and end <= 6000, "terminal order")
    result["next_seq"] = end
    sequence = range(end)
    if settlement and rollback and node == "C":
        require(gap and SETTLEMENT <= gap[1] < NEXT_BATTLE - 180, "invalid settlement resume")
        if gap[1] == SETTLEMENT:
            # Keep both branches if C received a snapshot before B re-settled.
            sequence = [*range(SETTLEMENT+1), *range(SETTLEMENT, end)]
    if loss:
        node, buyer, resume, owner = loss
        moving = 3 - buyer if owner == "C" else buyer
        if node == departing:
            result["next_seq"] = 300
            sequence = range(300)
        elif node != owner:
            require((300 if owner == "C" else 299) <= resume < 600, "invalid new chain start")
            # Do not overwrite or hide the discarded old-authority frame.
            sequence = [*range(300 if node == "C" else 299), *range(resume, 600)]
    for expected in sequence:
        if gap and gap[0] <= expected < gap[1]:
            frames.append(None)  # No input was applied here. Verify a separate recovery point.
            continue
        start = pos
        seq, battle, count = struct.unpack("<QQB", take(17))
        # The terminal tick is a battle input, but its post-state can already
        # contain the *next* round's start cursor.
        r = sum(s < expected for s in terminals)
        cursor = starts[sum(s <= expected for s in (terminals if settlement and not final_loss else terminals[:-1]))]
        require((seq, battle, count) == (expected, cursor, 3 if seq else 1), f"header seq={expected}")
        for i in range(count):
            require(take(1) == bytes([i]), f"slot seq={seq}")
            payload = take(word())
            if seq == 0:
                require(payload[:4] in (b"CBO1", b"CBO2") and int.from_bytes(payload[4:12], "big") == lobby, "opening")
                result["version"] = payload[:4].decode()
                require(struct.unpack(">BQQQ", payload[20:45]) == (3, *players), "opening roster")
            elif settlement:
                expected_order = seq == SETTLEMENT + 1 and i == successor_slot
                original = (node != "B" or final_loss) and len(frames) == SETTLEMENT
                if (rollback or final_loss) and original and seq == SETTLEMENT and i == 0:
                    move = struct.pack(">cIBqq", b"B", 1, 1, 1500 << 32, 0) + bytes(8)
                    require(payload == move, "missing original winner movement")
                elif expected_order:
                    require(payload == struct.pack(">cBIII", b"S", 6, 2, 0, 0), "missing successor order")
                    orders[i].append((seq, 6, 0, 0))
                elif 480 <= seq <= SETTLEMENT and i and (seq != SETTLEMENT or original):
                    move = struct.pack(">cIBqq", b"B", 1, 1, (1500 if i == 2 else -1500) << 32, 0) + bytes(8)
                    if payload == move:
                        moved.add(i)
                    else:
                        require(i == 1 and i not in moved and payload == bytes(9), f"wrong movement {seq}/{i}")
                elif seq >= NEXT_BATTLE + 20 and i == 3 - successor_slot and payload == struct.pack(">cIB", b"B",2,1)+bytes(24):
                    result.setdefault("first_new_movement", seq)
                else:
                    require(payload == bytes(9), f"unexpected action {seq}/{i}")
            elif loss:
                if node in (departing, "C") and len(frames) == 299 and i == buyer:
                    require(payload == struct.pack(">cBIII", b"S", 6, 1, 0, 0), "missing original boots order")
                elif expected >= 500 and i == moving and payload == b"B\0\0\0\1\1" + bytes(24):
                    moved.add(i)
                else:
                    require(payload == bytes(9), f"unexpected action seq={seq} slot={i}")
            elif payload.startswith(b"S"):
                require(seq < starts[r] - 180, f"late order seq={seq}")
                op, rnd, item, before = struct.unpack(">BIII", payload[1:])
                require(rnd == r+1, "wrong shop round")
                orders[i].append((seq, op, item, before))
            elif payload.startswith(b"B"):
                require(seq >= starts[r] and payload[1:5] == (r+1).to_bytes(4, "big"), f"battle phase seq={seq}")
                if seq < 600:
                    moved.add(i)
            else:
                require(payload == bytes(9), f"unexpected input seq={seq}")
        mid = pos
        require(len(take(word())) > 0, f"empty state seq={seq}")
        frames.append((data[start:mid], data[mid:pos]))
        result["frames"] += 1
    result["orders"] = orders
    require(pos == len(data), "trailing records")
    if settlement:
        require(result["version"] == "CBO2" and moved == {1,2}, "missing opening or lava movements")
        require(final_loss or node == "A" or "first_new_movement" in result, "no follower movement after settlement")
        return frames
    if loss:
        require(moved == (set() if node == departing else {moving}), "missing client movement after recovery")
        require(result["version"] == "CBO2", "missing match identity")
        return frames
    require(moved == {0, 1, 2}, "missing movement")
    # (operation, skill/item id, previous level or desired form).
    base = [[o for o in slot if o[0] < 300] for slot in orders]
    require(base[0] == [(1,1,40,0),(2,2,40,1),(3,2,40,1),(4,2,40,2),(299,6,0,0)], "host shop sequence")
    require([o[1:] for o in base[1]] == [(6,0,0),(7,0,0),(6,0,0),(6,6,0)], "buy/sell/rebuy")
    require([o[1:] for o in base[2]] == [(4,40,1),(1,40,0)], "form/learn")
    for rnd, expected in enumerate([[(6,6,0),(7,6,0),(6,0,0)],[(7,6,0),(6,0,0),(6,6,0)]], 1):
        if rnd < len(terminals):
            actual = [[o[1:] for o in slot if terminals[rnd-1] < o[0] < starts[rnd]] for slot in orders]
            wanted = [[v] for v in expected]
            if gap and rnd == 1 and gap[0] <= terminals[0]+600 < gap[1]:
                wanted[0] = []  # A upgrades boots on the tick C missed.
            require(actual == wanted, f"wrong orders round {rnd+1}")
    return frames


def verify_return(root, nodes, traces, after_cutoff=False, host="A", returning="C"):
    authority, player = nodes[host], nodes[returning]
    leave, resume = player["gap"]
    terminal = authority["terminals"][0]
    cutoff, battle = terminal + 600, terminal + 781
    if after_cutoff:
        require(leave == battle - 90 and leave <= authority["host_left"] < battle < resume < authority["terminals"][1],
                "returning player must see cutoff and miss first battle frame")
        require(player["orders"][0][5] == (cutoff, 6, 6, 0), "returning player missed last purchase")
    else:
        require(leave == terminal + 556 and leave <= authority["host_left"] <= cutoff < resume < battle,
                "returning player must miss cutoff and return before battle")
    require(authority["host_rejoined"] == resume and resume - authority["host_left"] > 60, "wrong host rejoin")
    require(authority["orders"][0][5] == (cutoff, 6, 6, 0), "missing last-tick upgrade")
    verify_restored(root, nodes, traces, host, returning, battle)
    if returning == "A":
        verify_move(traces[host], player, 0, battle, authority["terminals"][1])


def verify_restored(root, nodes, traces, host, returning, battle):
    player = nodes[returning]
    leave, resume = player["gap"]
    data = (root / returning / "recovered.bin").read_bytes()
    tag, seq, first, size = struct.unpack(">4sQQH", data[:22])
    require((tag, seq, first) == (b"CBU1", resume, battle), "wrong recovery cursor")
    # Raw opening body follows the 17-byte frame header, slot and u32 length.
    require(data[22:22+size] == traces[host][0][0][22:], "different match or opening")
    require(data[22+size:] == traces[host][resume-1][1][4:], "recovered World/Meta differs")
    require(player["next_seq"] - player["frames"] == resume - leave, "hidden or additional gap")
    player["confirmed_restored_state_after_seq"] = resume-1


def verify_move(frames, player, slot, battle, end):
    name = ("slot zero", "slot one")[slot]
    movement = struct.pack(">cIBqq", b"B", 2, 1, (1500 if slot == 0 else -1500) << 32, 0) + bytes(8)
    for tick in range(battle, end):
        raw, _ = frames[tick]
        offset = 17
        for i in range(slot + 1):
            require(raw[offset] == i, "wrong slot order")
            size = struct.unpack_from("<I", raw, offset + 1)[0]
            action = raw[offset+5:offset+5+size]
            offset += 5 + size
        if tick < player["gap"][1]:
            require(action == bytes(9), f"{name} moved before return")
        elif action == movement:
            player["first_resumed_move"] = tick
            return
        else:
            require(action == bytes(9), f"wrong {name} movement after return")
    raise ValueError(f"missing {name} movement after return")


def verify_absent(root, nodes, traces):
    host = nodes["B"]
    terminal, end = host["terminals"]
    cutoff, battle = terminal + 600, terminal + 781
    require(host["promoted_seq"] == cutoff + 1, "wrong promotion frame")
    for n in "AB":
        require(nodes[n]["orders"][0][5] == (cutoff, 6, 6, 0), "missing last-tick upgrade")
    for n, slot, departure in [("A", 0, cutoff+1), ("C", 1, terminal+481)]:
        player = nodes[n]
        leave, resume = player["gap"]
        require(leave == departure and battle < resume < end, f"{n} wrong absence")
        require(host[n.lower()+"_rejoined"] == resume, f"{n} wrong host rejoin")
        verify_restored(root, nodes, traces, "B", n, battle)
        verify_move(traces["B"], player, slot, battle, end)


def verify_handoff(events, node, new_owner, terminals, orders, third_shop):
    require(orders[0][5] == (terminals[0] + 600, 6, 6, 0), "missing last-tick upgrade")
    seq = terminals[1] + 1 if third_shop else terminals[0] + 601
    return verify_transfers(events, node, [("B", new_owner, seq)])[0]


def verify_chain(events, node, ids, terminals, orders):
    require(orders[0][5] == (terminals[0] + 600, 6, 6, 0), "missing last-tick upgrade")
    return verify_transfers(events, node, [
        ("B", ids[1], terminals[0] + 601),
        ("C", ids[2], terminals[1] + 1),
        ("A", ids[0], terminals[1] + 601),
    ])


def verify_transfers(events, node, plan):
    names = {"handoff_next_seq", "owner_requested", "verified_successor", "takeover_emitted",
             "takeover_received", "new_host_frame", "new_client_frame"}
    observed = [e for e in events if e["event"] in names]
    times = [e["us"] for e in observed]
    require(times == sorted(times), "handoff event order")
    previous, results = "A", []
    for owner, identity, seq in plan:
        expected = [("handoff_next_seq", str(seq))]
        if node == previous:
            expected.append(("owner_requested", str(identity)))
        expected += [("verified_successor", str(identity)),
                     ("takeover_emitted" if node == owner else "takeover_received", str(seq)),
                     ("new_host_frame" if node == owner else "new_client_frame", str(seq))]
        rows, observed = observed[:len(expected)], observed[len(expected):]
        require([(e["event"], e["value"]) for e in rows] == expected,
                f"wrong handoff boundary or authority {previous}->{owner}")
        results.append(dict(next_seq=seq, successor=identity, role="host" if node == owner else "client",
                            local_wait_us=rows[-1]["us"]-rows[0]["us"]))
        previous = owner
    require(not observed, "unexpected extra handoff")
    return results


def verify_loss(root, traces, resume, owner="B", automatic=False, departing="A"):
    behind = "B" if departing == "A" else "A"
    require(owner in (behind, "C"), "outgoing host cannot succeed itself")
    old, missed, buyer = (traces[n] for n in (departing, behind, "C"))
    follower = behind if owner == "C" else "C"
    fork, old_end = (300,299) if owner == "C" else (299,300)
    reference = traces[owner]
    require(len(old) == 300 and len(reference) == 600 and len(traces[follower]) == old_end + 600 - resume, "branch lengths")
    require(old == buyer[:300], "buyer never applied the old host's exact last purchase")
    require(missed[:299] == old[:299], "pre-loss divergence")
    if owner == behind:
        require(missed[299][0] != old[299][0] and missed[299][1] != old[299][1], "missing controlled fork")
    points = [(follower, resume)]
    if automatic:
        points.append((owner, fork))
    for n, cursor in points:
        data = (root / n / "recovered.bin").read_bytes()
        tag, seq, battle, size = struct.unpack(">4sQQH", data[:22])
        require((tag, seq, battle) == (b"CBU1", cursor, 480), "wrong recovery cursor")
        require(data[22:22+size] == reference[0][0][22:], "unrelated recovery opening")
        require(data[22+size:] == reference[cursor-1][1][4:], "state differs from new owner")
    require(traces[follower][old_end:] == reference[resume:], "post-migration divergence")


def verify_settlement(root, traces, resume, rollback=False):
    a, b, c = (traces[n] for n in "ABC")
    start = SETTLEMENT + 1
    lower = SETTLEMENT if rollback else start+1
    require(lower <= resume < NEXT_BATTLE - 180, "recovery outside settlement window")
    require(len(a) == start and len(b) == NEXT_BATTLE+120 and
            len(c) == len(b) + int(resume == SETTLEMENT), "branch lengths")
    require(a == c[:start] and a[:-1] == b[:SETTLEMENT], "original chain mismatch")
    require(a[-1][0] != b[SETTLEMENT][0], "terminal input not replaced")
    if rollback:
        require(a[-1][1] != b[SETTLEMENT][1], "expected a changed terminal World")
    else:
        require(a[-1][1] == b[SETTLEMENT][1], "successor settlement differs")
    require(c[start:resume] == [None]*(resume-start), "snapshot counted as live applications")
    data = (root / "C" / "recovered.bin").read_bytes()
    tag, seq, battle, size = struct.unpack(">4sQQH", data[:22])
    cursor = 480 if resume == SETTLEMENT else NEXT_BATTLE
    require((tag, seq, battle) == (b"CBU1", resume, cursor), "wrong recovery cursor")
    require(data[22:22+size] == b[0][0][22:], "different opening")
    require(data[22+size:] == b[resume-1][1][4:], "recovered shop differs")
    require(b[resume:] == c[max(start,resume):], "second round divergence")


def expected_checkpoint(trace):
    # Build the expected checkpoint from the locally applied last frame
    # and the original opening. Do not trust another peer's claimed hash.
    opening = trace[0][0][22:]
    last_header, last_body = trace[-1]
    seq, battle = struct.unpack_from("<QQ", last_header)
    require(seq + 1 == len(trace), "wrong terminal frame")
    header = struct.pack(">4sQQH", b"CBU1", seq + 1, battle, len(opening))
    return header + opening + last_body[4:]


def verify_final_notice(trace, notice, match_id):
    def digest(raw):
        h = 0xcbf29ce484222325
        for byte in raw:
            h = ((h ^ byte) * 0x100000001b3) & 0xffffffffffffffff
        return h

    data = expected_checkpoint(trace)
    seq = len(trace)-1
    opening = trace[0][0][22:]
    require(opening[45:53] == struct.pack(">Q",match_id) and opening[53:].split(b"|")[1] == b"1",
            "wrong final match or round count")
    raw = trace[-1][0]
    wire = b"CBEND\x01" + struct.pack(">QQQBQH",match_id,digest(opening),digest(data),4,seq,3)
    pos = 17
    for i in range(3):
        slot, size = struct.unpack_from("<BI", raw, pos)
        require(slot == i and size <= 4096, "final slot or size")
        pos += 5
        wire += struct.pack(">BH", i, size) + raw[pos:pos+size]
        pos += size
    require(pos == len(raw) and wire == notice and len(wire) <= 4096, "wrong final input notice")


def verify_terminal(data, trace, events, publisher, final_loss=False):
    require(data == expected_checkpoint(trace), "terminal differs from locally applied result")
    seq = len(trace)-1
    name = "terminal_verified" if final_loss else ("terminal_published" if publisher else "terminal_received")
    milestones = [(e["event"], e["value"]) for e in events
                  if e["event"] in ("complete","terminal_published","terminal_received","terminal_verified","release")]
    require(milestones == [("complete",str(seq+1)),(name,str(seq+1)),("release","1")],
            "wrong or missing terminal evidence during release window")
    return hashlib.sha256(data).hexdigest()


def evaluate(root):
    m = load(root / "manifest.json")
    ids = list(map(int, m["ids"]))
    players = [ids[0], *sorted(ids[1:])]
    errors, control, nodes, traces = [], [], {}, {}
    terminal_errors = []
    notice_errors = []
    try:
        controller = load(root / "controller.json")
        if controller["error"]:
            control.append(controller["error"])
        if controller.get("launch_attempts") == []:
            # Only an explicit controller record establishes NOT_RUN. A lost
            # status file or incomplete collection is not evidence of non-start.
            if not any((root / n / f).exists() for n in "ABC"
                       for f in ("pid.txt","events.jsonl","result.json","frames.bin","exit.txt")):
                return dict(run_id=m["run_id"], nodes={}, frame_errors=[],
                            control_errors=control or ["no launch attempted"], match_status="NOT_RUN",
                            frames_equal=None, applied_frames_match=None, recovery_verified=None,
                            handoff_verified=None, passed=False)
            control.append("worker evidence contradicts empty launch list")
    except (OSError, ValueError, KeyError) as e:
        control.append(str(e))
    full = m["target_frames"] == 6000
    # Historical runs played three rounds including overtime, without a fixed schedule field.
    planned = m.get("scheduled_rounds")
    rounds = planned if planned in (2, 3) else 3
    former_host = m.get("fault_mode") == "handoff-rejoin"
    absent = m.get("fault_mode") == "rejoin-after-loss"
    reference, returning = ("B", "AC") if absent else (("B", "A") if former_host else ("A", "C"))
    if absent and (planned != 2 or ids[1] != players[2]):
        errors.append("absent rejoin needs two rounds and B in slot 2")
    after_cutoff = m.get("fault_mode") == "leave-c-kickoff2" or former_host
    rejoin = m.get("fault_mode") == "leave-c-shop2" or after_cutoff or absent
    third_shop = m.get("fault_mode") in ("handoff-shop3", "handoff-overtime")  # also read historical runs
    chain = m.get("fault_mode") == "handoff-chain"
    handoff = m.get("fault_mode") == "handoff-shop2" or third_shop or chain or former_host
    if chain and planned != 3:
        errors.append("expected three scheduled rounds for chain")
    automatic = m.get("fault_mode") == "loss-auto"
    successor_loss = m.get("fault_mode") == "loss-successor"
    departing, behind = ("B", "A") if successor_loss else ("A", "B")
    loss = m.get("fault_mode") == "loss-cutoff" or automatic or successor_loss
    final_loss = m.get("fault_mode") == "loss-final"
    settlement = m.get("fault_mode") == "loss-settlement" or final_loss
    if planned is not None and (not full or settlement or planned not in (2, 3)
                                or (third_shop and planned != 3) or not m.get("capture_terminal")):
        errors.append("invalid scheduled match")
    rollback = settlement and not final_loss and m.get("settlement_policy") == "replace-tail-v1"
    elected = None if automatic else behind
    if (m.get("fault_mode", "none") != "none" and not (rejoin or handoff or loss or settlement)) or ((rejoin or handoff or settlement) and not full) or (loss and full):
        errors.append("invalid unified scenario")
    if m["target_frames"] not in (600,6000) or (m["example"], m["app_id"], len(set(players))) != ("steam_unified", 908660, 3):
        errors.append("wrong run type or roster")
    for i, n in enumerate("ABC"):
        folder = root / n
        info = nodes[n] = {"frames": 0}
        try:
            info["exit"] = int((folder / "exit.txt").read_text().strip())
            if info["exit"]:
                control.append(f"{n}: worker status {info['exit']}")
            info["result"] = load(folder / "result.json")
        except (OSError, ValueError, KeyError) as e:
            control.append(f"{n}: {e}")
        try:
            art = load(folder / "artifacts.json")
            require(all(m[k] == art[k] for k in ("exe_sha256", "dll_sha256")), "binary mismatch")
            require(int(art["app_id"]) == m["app_id"], "AppID")
            events = [json.loads(s) for s in (folder / "events.jsonl").read_text().splitlines()]
            def values(name):
                return [e["value"] for e in events if e["event"] == name]
            slot = players.index(ids[i])
            require(values("run") == [m["run_id"]] and values("node") == [n], "identity")
            pid_path = folder / "pid.txt"
            if not pid_path.is_file() or values("pid") != [pid_path.read_text().strip()]:
                control.append(f"{n}: worker PID mismatch")
            require(values("steam_id") == [str(ids[i])] and values("verified_owner") == [str(ids[0])], "Steam roster")
            require(values("slot") == [str(slot)] and values("auth")[-1:] == ["100"], "slot/auth")
            info.update(slot=slot, lobby=values("lobby")[0], gold=values("gold"), reqframe=values("reqframe"))
            raw = (folder / "frames.bin").read_bytes()
            info["trace_sha256"] = hashlib.sha256(raw).hexdigest()
            terminals = list(map(int, values("terminal_seq")))
            require(len(terminals)==(1 if settlement else rounds if full else 0), "settlement count")
            gap = None
            if settlement:
                cut = SETTLEMENT
                settled = [("terminal_seq",cut), ("winner",0), ("post_round_gold","70,70,70")]
                if final_loss:
                    if n in "AB":
                        notice_size = values("notice_sent" if n == "A" else "notice_received")[0]
                    if n == "A":
                        expected = settled + [("withheld_snapshot_before_sdk",cut+1),("notice_sent",notice_size),
                                              ("withheld_before_sdk",cut),("owner_requested",ids[1]),
                                              ("left_without_handoff",cut+1)]
                    elif n == "B":
                        expected = [("verified_successor",ids[1]),("pre_migration",cut),
                                    ("notice_received",notice_size),("takeover_emitted",cut+1)] + settled
                    else:
                        expected = settled
                    expected.append(("complete",cut+1))
                elif n == "A":
                    expected = settled + [("withheld_before_sdk",cut), ("owner_requested",ids[1]),
                                          ("left_without_handoff",cut+1)]
                elif n == "B":
                    expected = [("verified_successor",ids[1]), ("pre_migration",cut),
                                ("takeover_emitted",cut)] + settled + [("submit_order",cut+1),("final_gold",65)]
                else:
                    resume = int(values("resume_seq")[0])
                    gap = (cut+1, resume)
                    info["resume_seq"] = resume
                    policy = [("replaced_settlement","true"), ("discarded",1)] if rollback else [
                              ("verified_shop_ticks",resume-cut-1), ("discarded",0)]
                    expected = settled + [("verified_successor",ids[1]), ("pre_migration",cut+1)] + policy
                    expected += [("shop_changed","false"), ("resume_seq",resume)]
                    if rollback and resume == cut:
                        expected.append(("resettled",cut))
                    expected.append(("final_gold",65))
                names = {"terminal_seq","winner","post_round_gold","withheld_before_sdk","owner_requested",
                         "left_without_handoff","verified_successor","pre_migration","takeover_emitted","submit_order",
                         "verified_shop_ticks","discarded","shop_changed","resume_seq","final_gold","handoff_next_seq",
                         "replaced_settlement","resettled"}
                if final_loss:
                    names.update(("withheld_snapshot_before_sdk","notice_sent","notice_received","complete"))
                seen = [(e["event"],e["value"]) for e in events if e["event"] in names]
                require(seen == [(k,str(v)) for k,v in expected], "settlement event order")
                info["settlement_events"] = dict(seen)
            if absent:
                require(not values("owner_requested") and not values("takeover_received"), "unexpected handoff")
                if n == "A":
                    require(values("absent_before_departure") == [str(ids[2])], "C not absent")
                if n == "B":
                    require(values("sole_owner") == [str(ids[1])], "B not sole owner")
                    for name in ("promoted_seq", "a_rejoined", "c_rejoined"):
                        require(len(values(name)) == 1, f"missing or repeated {name}")
                        info[name] = int(values(name)[0])
                else:
                    require(values("rejoined_lobby") == [info["lobby"]], "different rejoin lobby")
                    order = ["leave_seq","rejoined_lobby","rejoin_owner","reconnect_req","resume_seq"]
                    require([e["event"] for e in events if e["event"] in order] == order, "wrong rejoin sequence")
            if rejoin and n in returning:
                require(len(values("leave_seq")) == len(values("resume_seq")) == 1 and
                        values("leave_seq") == values("reconnect_req"), "missing recovery events")
                if former_host or absent or values("rejoin_owner"):
                    require(values("rejoin_owner") == [str(ids["ABC".index(reference)])], "wrong rejoin owner")
                gap = tuple(map(int, (values("leave_seq")[0], values("resume_seq")[0])))
                require(values("resume_battle_seq") == [str(terminals[0]+781)], "wrong battle seq")
                info["gap"] = gap
            if rejoin and not absent and n == reference:
                require(len(values("host_left")) == len(values("host_rejoined")) == 1, "host membership")
                info.update(host_left=int(values("host_left")[0]), host_rejoined=int(values("host_rejoined")[0]))
            branch = None
            if loss:
                buyer = players.index(ids[2])
                resume = None
                loss_events = events
                if successor_loss:
                    # Verify the first cooperative switch independently of B's later loss.
                    boundary = [i for i, e in enumerate(events) if e["event"] in ("new_host_frame", "new_client_frame")]
                    require(len(boundary) == 1, "missing or repeated first handoff")
                    end = boundary[0] + 1
                    info["handoff"] = verify_transfers(events[:end], n, [("B", ids[1], 120)])[0]
                    loss_events = events[end:]
                if n == departing:
                    expected = [("purchase_gold",55),("withheld_before_sdk",299)]
                    if not automatic:
                        expected.append(("owner_requested",ids["ABC".index(behind)]))
                    expected.append(("left_without_handoff",300))
                else:
                    owner_id = int([e["value"] for e in loss_events if e["event"] == "verified_successor"][0])
                    require(owner_id in ids and owner_id != ids["ABC".index(departing)], "unexpected successor")
                    owner = "ABC"[ids.index(owner_id)]
                    require(elected in (None,owner), "successor disagreement")
                    elected = owner
                    retained = owner == "C"
                    gold = 55 if retained else 60
                    expected = [("submit_order",299),("purchase_gold",55)] if n=="C" else []
                    expected += [("verified_successor",owner_id),("pre_migration",300 if n=="C" else 299)]
                    if n == owner:
                        expected.append(("takeover_emitted",300 if retained else 299))
                    else:
                        resume = int(values("resume_seq")[0])
                        expected += [("discarded",int(not retained)),("shop_changed",str(not retained).lower()),
                                     ("resume_seq",resume)]
                        info["resume_seq"] = resume
                    expected += [("restored_gold",gold),("final_gold",gold)]
                branch = n, buyer, resume, elected
                names = {"purchase_gold","withheld_before_sdk","owner_requested","left_without_handoff",
                         "verified_successor","pre_migration","takeover_emitted","restored_gold","final_gold",
                         "submit_order","discarded","shop_changed","resume_seq","handoff_next_seq","takeover_received"}
                seen = [(e["event"],e["value"]) for e in loss_events if e["event"] in names]
                require(seen == [(k,str(v)) for k,v in expected], "loss evidence/order")
                require(not values("stale_offer"), "unexpected input")
                info["loss_events"] = dict(seen)
            traces[n] = parse(raw, int(info["lobby"]), players, info, terminals, gap, branch,
                              (n, players.index(ids[1])) if settlement else None, rollback, final_loss, rounds, departing)
            if planned is not None:
                verify_schedule(traces[n][0][0][22:], planned, values("scheduled_rounds"), values("draw"))
                info.update(scheduled_rounds=planned, draw=values("draw") == ["true"])
            if final_loss and n in "AB":
                try:
                    notice = (folder/"terminal-notice.bin").read_bytes()
                    require(notice_size == str(len(notice)), "notice byte count")
                    verify_final_notice(traces[n], notice, int(m["run_id"].rsplit("-",1)[1],16))
                    info["notice_sha256"] = hashlib.sha256(notice).hexdigest()
                except (OSError, ValueError, KeyError, IndexError, struct.error) as e:
                    notice_errors.append(f"{n}: {e}")
            if m.get("capture_terminal") or final_loss:
                try:
                    info["terminal_sha256"] = verify_terminal(
                        (folder/"terminal.bin").read_bytes(), traces[n], events, n == ("B" if absent or (handoff and not chain) else "A"), final_loss)
                except (OSError, ValueError, KeyError, IndexError, struct.error) as e:
                    terminal_errors.append(f"{n}: {e}")
            result = dict(run_id=m["run_id"], node=n, slot=slot, frames=info["frames"])
            if info["version"] == "CBO2":
                result["next_seq"] = info["next_seq"]
                require(values("applied_count")==[str(info["frames"])], "wrong applied count")
            if "result" in info and info["result"] != result:
                control.append(f"{n}: incorrect result")
            require(values("complete") == [str(info["next_seq"])], "completion")
            if loss or settlement:
                if values("release") != ["1"] or values("exit_ready") != ["1"]:
                    control.append(f"{n}: release or teardown")
                continue
            require(values("stale_offer") == ["3"], "rejections")
            submitted = ["1"] * [4,4,2][slot] + (["299","299"] if slot == 0 else []) + ["300"]
            if full:
                info.update(terminals=terminals, scores=values("scores"), after_shop=values("after_shop_gold"), post_round=values("post_round_gold"))
                submitted.extend(str(s+(600 if (rejoin or handoff) and slot==0 and i==0 else 21)) for i,s in enumerate(terminals[:-1]) for _ in range(2))
                if handoff:
                    if chain:
                        info["handoffs"] = verify_chain(events, n, ids, terminals, info["orders"])
                    else:
                        info["handoff"] = verify_handoff(events, n, ids[1], terminals, info["orders"], third_shop)
                    for name in ("catchup_frames","max_pending","pending_after_first_new"):
                        if values(name):
                            info[name] = int(values(name)[0])
                require(values("old_move") == [str(s+791) for s, winner in zip(terminals[:-1], [2,1]) if slot==winner], "old movement input")
                cutoffs = ["299"]+[str(s+600) for s in terminals[:-1]]
                gold = ["26,49,46","31,67,51","49,72,56"][:rounds]
                if gap and gap[0] <= terminals[0]+600 < gap[1]:
                    del cutoffs[1], gold[1]
                require(values("shop_cutoff")==cutoffs, "shop cutoff")
                require(info["scores"]==["0,1,0","0,1,1","0,2,1"][:rounds] and values("finished")==[str(info["next_seq"])], "scheduled match result")
                require(info["after_shop"]==gold and info["post_round"]==["36,59,56","41,77,61","59,82,66"][:rounds], "gold ledger")
            require(values("submit_order") == submitted, "input script")
            if values("release") != ["1"] or values("exit_ready") != ["1"]:
                control.append(f"{n}: release or teardown")
        except (OSError, ValueError, KeyError, IndexError, struct.error) as e:
            errors.append(f"{n}: {e}")
    if len(traces) == 3 and len({info["lobby"] for info in nodes.values()}) != 1:
        errors.append("different lobbies")
    if loss and not errors:
        try:
            follower = behind if elected == "C" else "C"
            verify_loss(root, traces, nodes[follower]["resume_seq"], elected, automatic, departing)
        except (OSError, ValueError, KeyError, IndexError, struct.error) as e:
            errors.append(f"loss: {e}")
    if settlement and not final_loss and not errors:
        try:
            verify_settlement(root, traces, nodes["C"]["resume_seq"], rollback)
        except (OSError, ValueError, KeyError, IndexError, struct.error) as e:
            errors.append(f"settlement: {e}")
    for n in ("" if loss or (settlement and not final_loss) else "ABC".replace(reference,"")):
        if reference in traces and n in traces:
            if len(traces[reference]) != len(traces[n]):
                errors.append(f"{n}: different final frame")
            for seq, (a, b) in enumerate(zip(traces[reference], traces[n])):
                if b is None and rejoin and n in returning:
                    continue
                if a != b:
                    cause = "input" if a[0] != b[0] else "World/Meta"
                    errors.append(f"{n}: first {cause} difference at seq={seq}")
                    break
    if rejoin and not errors:
        try:
            if absent:
                verify_absent(root, nodes, traces)
            else:
                verify_return(root, nodes, traces, after_cutoff, reference, returning)
        except (OSError, ValueError, KeyError, IndexError, struct.error) as e:
            errors.append(f"rejoin: {e}")
    match = not errors and len(traces) == 3
    terminal = None
    if final_loss:
        hashes = [nodes[n].get("notice_sha256") for n in "AB"]
        if None in hashes or len(set(hashes)) != 1:
            notice_errors.append("expected identical original and received terminal input")
    if m.get("capture_terminal") or final_loss:
        hashes = [node.get("terminal_sha256") for node in nodes.values()]
        if len(hashes) != 3 or None in hashes or len(set(hashes)) != 1:
            terminal_errors.append("expected three identical terminal snapshots")
        terminal = not terminal_errors
    return dict(run_id=m["run_id"], nodes=nodes, frame_errors=errors, control_errors=control,
                frames_equal=match if final_loss or not (rejoin or loss or settlement) else None, applied_frames_match=match,
                final_notice_verified=not notice_errors if final_loss else None, notice_errors=notice_errors,
                loss_successor=elected if loss or settlement else None,
                loss_verified=match and not notice_errors if loss or settlement else None,
                settlement_verified=match if settlement else None,
                rollback_verified=match if (loss and elected==behind) or rollback else None,
                retained_purchase_verified=match if loss and elected=="C" else None,
                recovery_verified=match if rejoin else None, handoff_verified=match if handoff or successor_loss else None,
                owner_change_while_away_verified=match if absent else None,
                terminal_snapshot_verified=terminal, terminal_errors=terminal_errors,
                passed=match and not control and not terminal_errors and not notice_errors)


if __name__ == "__main__":
    root = Path(sys.argv[1])
    report = evaluate(root)
    (root / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps(report))
    sys.exit(0 if report["passed"] else 1)
