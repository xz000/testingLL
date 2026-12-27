"""Check a live LobbyChatUpdate experiment. All intervals are local to one node."""
import json
import sys
from pathlib import Path


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def require(ok, message):
    if not ok:
        raise ValueError(message)


def check_node(folder, manifest, node, out):
    rows = [json.loads(s) for s in (folder / "events.jsonl").read_text().splitlines()]
    ids = list(map(str, manifest["ids"]))
    role = manifest["nodes"].index(node)
    local = ids[role]
    out["exit"] = int((folder / "exit.txt").read_text(encoding="utf-8-sig"))
    out["final_event"] = rows[-1]["event"] if rows else None

    def events(name):
        return [r for r in rows if r["event"] == name]

    def one(name):
        found = events(name)
        require(len(found) == 1, f"expected one {name}, found {len(found)}")
        return found[0]

    def value(name):
        return one(name)["value"]

    def at(name):
        return one(name)["us"]

    def check_order(*names):
        times = [at(name) for name in names]
        require(times == sorted(times), f"invalid sequence {names}")

    out["changes"] = [r["value"] for r in events("member_callback")]
    out["owner_and_hint"] = [[r["us"], r["value"]] for r in events("owner_and_hint")]
    out["lobby"] = value("lobby")
    out["owner"] = value("final_owner")
    out["published"] = [r["value"] for r in events("hint_published")]
    require(value("initial_owner") == ids[0] and out["owner"] in ids[1:], "wrong owner")
    require(value("initial_members") == value("final_members") == ",".join(ids), "wrong members")
    require(value("node") == node and value("steam_id") == local, "wrong Steam identity")
    require(value("run") == value("verified_match") == manifest["run_id"], "wrong match")
    require(events("auth")[-1]["value"] == "100", "not authenticated")
    check_order("go", "initial_owner", "return_marker", "final_owner", "release", "exit_ready")
    if role == 0:
        check_order("published", "leave_call", "join_call", "joined_again", "return_marker")
        require(all(value(k) == out["lobby"] for k in ("leave_call", "join_call", "joined_again")),
                "changed lobby")
        out["leave_to_join_call_us"] = at("join_call") - at("leave_call")
        out["leave_to_joined_us"] = at("joined_again") - at("leave_call")
    else:
        check_order("saw_waiting", "saw_playing", "observer", "return_marker")
        out["observer"] = value("observer")
        out["null_times_us"] = [r["us"] for r in events("member_data_null")]
        changes, dispatch = [], []
        batches = events("callback_dispatch")
        if batches:
            require(len(batches) == len(out["changes"]), "missing callback dispatch number")
        for i, item in enumerate(out["changes"]):
            who, what, us = item.split(":")
            if who == ids[0] and at("observer") <= int(us) <= at("final_owner"):
                changes.append((what, int(us)))
                if batches:
                    dispatch.append(int(batches[i]["value"]))
        out["creator_events"] = changes
        out["list_saw_absence"] = any(r["value"] == "false" for r in events("creator_present"))
        out["reads"] = int(value("reads_before_marker"))
        out["pumps"] = int(value("pumps_before_marker"))
        stall = role == 1 and manifest.get("lobby_stall", False)
        expected = "stall" if stall else ("deferred" if role == 1 else "continuous")
        require(out["observer"] == expected, "wrong observer schedule")
        require(out["reads"] == (0 if expected == "deferred" else out["pumps"]), "wrong list sampling")
        require(stall or out["pumps"] > 0, "no observation window")
        require([c[0] for c in changes] == ["Left", "Entered"], "missing, duplicate or reversed creator callbacks")
        out["callback_gap_us"] = changes[1][1] - changes[0][1]
        require(out["callback_gap_us"] >= 0, "callback time reversal")
        if dispatch:
            out["dispatch"] = dispatch
            out["same_dispatch"] = dispatch[0] == dispatch[1]
        if stall:
            check_order("observer", "stall_begin", "stall_end", "first_after_stall_present", "final_owner")
            out["stall_us"] = at("stall_end") - at("stall_begin")
            require(out["stall_us"] >= 1_800_000 and len(dispatch) == 2, "invalid stall or dispatch log")
            out["first_present"] = value("first_after_stall_present") == "true"
            out["both_by_first_sample"] = at("stall_end") <= changes[0][1] <= changes[1][1] <= at("first_after_stall_present")
    if events("owner_source"):
        out["owner_source"] = value("owner_source")
        out["owner_history"] = [[r["us"], r["value"]] for r in events("steam_owner")]
        require(out["owner_source"] == "steam" and not out["published"] and not out["owner_and_hint"],
                "unexpected owner hint")
        require(out["owner_history"] and out["owner_history"][-1][1] == out["owner"], "wrong owner history")
        if role:
            out["recent_return"] = value("recent_return") == "true"
            require(out["recent_return"], "production observer missed return")
    else:
        # Older comparison runs deliberately published a synthetic hint.
        require(out["published"] == ([local] if local == out["owner"] else []), "unexpected publisher")
    evidence = read(folder / "artifacts.json")
    for key in ("exe_sha256", "dll_sha256"):
        require(evidence[key] == manifest[key], f"wrong {key}")
    require(str(evidence["app_id"]) == "908660" and int(value("pid")) == int((folder / "pid.txt").read_text()),
            "wrong app or PID")
    require((folder / "frames.bin").stat().st_size == 0, "unexpected frames")
    require(read(folder / "result.json") == dict(run_id=value("run"), node=node, lobby=out["lobby"], frames=0),
            "invalid result")
    require(out["exit"] == 0, "nonzero exit")


def report(root):
    m = read(root / "manifest.json")
    require(m["fault_mode"] == "lobby-events" and m["target_frames"] == 0 and m["app_id"] == 908660
            and m["nodes"] in (list("BC"), list("ABC")) and len(set(m["ids"])) == len(m["nodes"]) == len(m["ids"]),
            "not a lobby-only run")
    data = dict(run_id=m["run_id"], nodes={}, errors=[], gameplay="NOT_RUN")
    for node in m["nodes"]:
        out = data["nodes"][node] = {}
        try:
            check_node(root / node, m, node, out)
        except (OSError, ValueError, KeyError, IndexError, TypeError) as exc:
            data["errors"].append(f"{node}: {exc}")
    if any(n.get("owner_source") for n in data["nodes"].values()):
        require_source = {n.get("owner_source") for n in data["nodes"].values()}
        if require_source != {"steam"}:
            data["errors"].append("inconsistent owner sources")
    for key in ("lobby", "owner"):
        values = {n.get(key) for n in data["nodes"].values()}
        if None in values or len(values) != 1:
            data["errors"].append(f"missing or inconsistent {key}")
    data["observation"] = "FAIL" if data["errors"] else "PASS"
    data["control"] = "FAIL" if read(root / "controller.json")["error"] else "PASS"
    return data


if __name__ == "__main__":
    path = Path(sys.argv[1])
    data = report(path)
    body = json.dumps(data, indent=2)
    (path / "report.json").write_text(body + "\n", encoding="utf-8")
    print(body)
    sys.exit(int(data["control"] != "PASS" or data["observation"] != "PASS"))
