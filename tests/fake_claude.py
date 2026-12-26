#!/usr/bin/env python3
"""Stands in for the claude CLI: speaks the same stream format and follows a scripted scenario. Costs nothing."""
import json, os, re, sys, time
from pathlib import Path
args = sys.argv
sc = Path(os.environ["FAKE_DIR"])
sid = args[args.index("--resume") + 1] if "--resume" in args else args[args.index("--session-id") + 1]
def emit(**d): print(json.dumps(d), flush=True)
emit(type="system", subtype="init", session_id=sid)
msg = json.loads(sys.stdin.readline())["message"]["content"][0]["text"]
if "--tools" in args:  # a question from the user: read-only, and never the original conversation
    n = 0.5 if "--fork-session" in args else 0.02
    with open(sc / "asks.log", "a") as f: f.write(json.dumps({"args": args[1:], "msg": msg}) + "\n")
    if "slow" in msg: time.sleep(20)
    emit(type="assistant", message={"id": "m1", "usage": {"input_tokens": 10, "output_tokens": 5}, "content": [{"type": "text", "text": "Because **it is safer**."}]})
    emit(type="result", subtype="success", is_error=False, result="Because **it is safer**.\n\n- `one`\n- two", total_cost_usd=n, duration_ms=900, modelUsage={"x": {"inputTokens": 10, "outputTokens": 5}}); sys.stdin.read(); sys.exit()
mem = sc / (sid + ".json")
st = json.loads(mem.read_text()) if mem.exists() else {"n": 0, "cost": 0}
if "out" not in st:
    st["out"] = re.search(r"must be to write `(.+?)`", msg)[1]
name = Path(st["out"]).stem; fid = Path(st["out"]).parts[-3]
st["n"] += 1; st["cost"] += 0.1
with open(sc / "calls.log", "a") as f: f.write(json.dumps({"f": fid, "name": name, "n": st["n"], "resume": "--resume" in args, "model": args[args.index("--model") + 1], "msg": msg[-400:]}) + "\n")
mem.write_text(json.dumps(st))
def flag(x):
    p = sc / f"{x}-{name}"
    if p.exists(): p.unlink(); return True
if flag("limit"):
    emit(type="rate_limit_event", rate_limit_info={"status": "rejected", "resetsAt": time.time() - 58, "unifiedWindows": {}})
    emit(type="result", subtype="success", is_error=True, result="You've hit your session limit", total_cost_usd=st["cost"]); sys.exit(1)
if flag("crash"): sys.exit(3)
if flag("budget"):
    emit(type="result", subtype="error_max_budget_usd", is_error=True, total_cost_usd=1.4); sys.exit(1)
if flag("hang"):
    emit(type="assistant", message={"content": [{"type": "text", "text": "waiting for a message"}]})
    extra = json.loads(sys.stdin.readline())["message"]["content"][0]["text"]
    (sc / "heard").write_text(extra)
out = {"status": "done", "summary": "ok", "decisions": [name + " chose A"]}
if name == "triage":
    out["queue"] = [{"id": "MV2-002", "status": "ready"}, {"id": "MV2-001", "status": "ready", "depends_on": ["MV2-002"]}, {"id": "MV2-003", "status": "ready"}, {"id": "MV2-072", "status": "in_progress"}]
if name == "brainstorm": out["verdict"] = "already_done" if flag("exists") else "build"
if name == "brainstorm": out.update(interpretation="Build X", features=["Do X"], screens=["Home"], changes=[{"kind": "new", "what": "A table"}])
if name == "planner": out.update(waves=[[{"lane": "BE-1", "repo": "mimir-backend"}, {"lane": "FE-1", "repo": "mimir-frontend"}]], answer="use B")
if name == "planner" and flag("nothing"): out.update(waves=[], reply="It already works that way")
if name.startswith("tester"):
    out.update(passed=2, failed=0, manual=1, failures=[])
    if flag("fail"): out.update(failed=1, failures=[{"repo": "mimir-backend", "case": "TC-1", "detail": "boom"}])
q = sc / f"ask-{name}"
if q.exists():
    out = {"status": "question", "summary": "", "questions": [{"question": "A or B?", "options": ["A", "B"], "recommended": "A", "on_timeout": q.read_text() or "recommended"}]}; q.unlink()
if not flag("nofile"): Path(st["out"]).write_text(json.dumps(out))
emit(type="assistant", message={"content": [{"type": "text", "text": "finished"}]})
emit(type="result", subtype="success", is_error=False, result="ok", total_cost_usd=st["cost"])
sys.stdin.read()
