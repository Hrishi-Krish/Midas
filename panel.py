"""What the page shows: the agents and what they are for, what needs the user, one task in detail, and its documents."""
import re, time
from pathlib import Path

import usage

REPOS = {"mimir-backend": "BE", "mimir-frontend": "FE"}
ROLE = {"triage": ("Queue planner", "Puts the features in a sensible build order"),
        "brainstorm": ("Brainstormer", "Works out exactly what this task should do, using what Mimir already has"),
        "planner": ("Planner", "Writes the build plan and settles questions from the builders"),
        "tester": ("Tester", "Writes test_cases.md and tries the task on a local build")}
_plans = {}


def lane_tasks(work):
    """{lane: [task titles]} from the feature's plan.md."""
    p = Path(work or "") / "plan.md"
    try:
        stamp = p.stat().st_mtime
        if _plans.get(p, (0,))[0] != stamp:
            text = p.read_text()
            titles = dict(re.findall(r"\*\*([BF]-\d+)\*\*:?\s*(.+)", text.replace("`", "")))
            lanes = {}
            for lane, cells in re.findall(r"^\|\s*((?:BE|FE)[\w-]*)\s*\|(.+)$", text, re.M):
                if names := [titles[t] for t in re.findall(r"\b[BF]-\d+\b", cells) if t in titles]:
                    lanes[lane] = names
            _plans[p] = (stamp, lanes)
        return _plans[p][1]
    except OSError:
        return {}


def lanes_of(f, r):
    """[(agent name, lane, repo)] of round r, named as run.py names them."""
    out = []
    for wave in ((f["steps"].get(f"plan-{r}") or {}).get("waves") or []):
        for x in wave:
            if x.get("repo") in REPOS and x.get("lane"):
                name = x["lane"] + (f"-r{r}" if r else "")
                out.append((f"{REPOS[x['repo']]}-" + re.sub(r"^(BE|FE)-?", "", name), x["lane"], x["repo"]))
    return out


def describe(f, name, lanes):
    if name in ROLE or name.startswith("tester"):
        return ROLE[name.split("-")[0]]
    side = "Backend" if name.startswith("BE") else "Frontend"
    if name.endswith("-fix"):
        return f"{side} fixer", f"Fixes {side.lower()} problems found by the checks and tests"
    lane = next((l for n, l, _ in lanes if n == name), name)
    tasks = lane_tasks(f["work"]).get(lane)
    return f"{side} builder {name.split('-', 1)[1]}", "Builds: " + "; ".join(tasks) if tasks else f"Builds the {side.lower()} part of this task"


def owner(key, fixers):
    kind = key.split("-")[0]
    if kind == "build":
        return key.split("-", 3)[3]
    if kind == "fix":
        return next((n for repo, n in fixers.items() if key.endswith(repo)), None)
    return {"spec": "brainstorm", "plan": "planner", "decide": "planner", "triage": "triage"}.get(kind)


PROGRAM = {"setup": "Set up", "baseline": "Check the untouched code", "checks": "Lint, tests and builds"}  # steps without AI
DOCS = [("brief.md", "Brief"), ("decisions.md", "Decisions"), ("plan.md", "Plan"), ("test_cases.md", "Test cases"), ("research.md", "Research")]
ORDER = ("setup", "brainstorm", "plan", "build", "checks", "test", "review")


def title(agent):
    return describe({"work": None}, agent, [])[0].lower()


def agents(f, s, logs):
    """Every agent of a task with its state, reason and last result, and those still to come."""
    fid, r, now = f["id"], f["round"], time.time()
    lanes = lanes_of(f, r)
    fixers = {repo: ("BE" if repo == "mimir-backend" else "FE") + "-fix" for repo in REPOS} | {repo: n for n, _, repo in lanes}
    tester = "tester" + (f"-r{r}" if r else "")
    who = lambda k: tester if k.startswith("test-") else owner(k, fixers)
    pending = {who(k) for k in f["pending"]}
    deciding = any(k.startswith("decide-") for k in f["pending"])
    results = {who(k): v.get("summary", "") for k, v in f["steps"].items()}
    asked = {q["agent"] for q in s["questions"] if q["feature"] == fid and q["state"] in ("open", "parked")}
    gate = f.get("gate") and not f["gate"]["answer"] and f["gate"]["step"]
    asks = {"brainstorm": ["brainstorm"], "plan": ["planner"], "build": list(fixers.values()), "checks": list(fixers.values())}.get(gate, [])
    over = f["status"] in ("built", "approved", "merged", "already_done", "deleted")
    out = []
    for n, a in f["agents"].items():
        name, purpose = describe(f, n, lanes)
        state, why = "finished", ""
        if n in asked:
            state, why = "you", "Asked you a question"
        elif n in asks:
            state, why = "you", f"Its {gate} needs your OK" if gate in ("brainstorm", "plan") else "Its work needs your OK"
        elif a["status"] == "working":
            state = "working"
        elif over:
            pass
        elif n in pending:
            state, err = "waiting", a.get("error")
            why = ("This task is on hold" if f["status"] != "building" and f["id"] != "QUEUE" else "Building is paused" if s["paused"] else "Claude usage limit reached" if (s["limit"].get("until") or 0) > now
                   else "The planner is settling its question" if deciding and n != "planner" else f"Trying again after an error: {err[:200]}" if err else "About to continue")
        elif n == "planner":
            state, why = "standby", "Called again if a builder has a question"
        elif n in fixers.values():
            state, why = "standby", "Called again if the checks or tests find problems"
        elif n == tester:
            state, why = "standby", "Called again to retest fixes"
        out.append({"feature": fid, "name": n, "title": name, "purpose": purpose, "model": a["model"], "status": a["status"], "cost": round(a["cost"], 2), "state": state, "reason": why,
                    "result": results.get(n) or "", "mail": len(f.get("mail", {}).get(n, [])), "log": logs.get((fid, n), [])})
    if fid != "QUEUE" and not over:
        for n in (["brainstorm"] if not r else []) + ["planner"] + [x[0] for x in lanes] + [tester]:
            step = {"brainstorm": "brainstorm", "planner": "plan", tester: "test"}.get(n, "build")
            if n not in f["agents"] and f"{r}-{step}" not in f["marked"]:
                name, purpose = describe(f, n, lanes)
                out.append({"feature": fid, "name": n, "title": name, "purpose": purpose, "model": "", "status": "idle", "cost": 0, "state": "upcoming", "reason": "", "result": "",
                            "mail": len(f.get("mail", {}).get(n, [])), "log": []})
    return out


def place(f):
    """Where a task stands in ORDER."""
    if f["status"] in ("built", "approved", "merged"):
        return "review"
    if f["gate"] and not f["gate"]["answer"]:
        return f["gate"]["step"]
    if f["from"] and not any(t["at"] > f["from"]["at"] for t in f["trail"]):  # moved by the user, and nothing has run since
        return f["from"]["step"]
    last = f["trail"][-1]["step"] if f["trail"] else ""
    if not last:  # older than the history: go by what is finished
        done = {k.split("-")[0] for k in f["steps"]}
        last = next((s for k, s in (("test", "test"), ("fix", "checks"), ("build", "build"), ("plan", "plan"), ("spec", "brainstorm")) if k in done), "")
    return {"baseline": "build", "fix": "checks", "you": "brainstorm"}.get(last, last) if f["env"] or last == "setup" else ""


def progress(f):
    """The running task: its place on the path, and when the step began."""
    return {"at": place(f), "since": f["trail"][-1]["at"] if f["trail"] else None, "about": about(f), "gate": f["gate"] and f["gate"]["step"]}


def about(f):
    return (f["steps"].get("spec") or {}).get("summary") or re.sub(r"^\*\*.+?\*\*[\s:.]*", "", f["line"])


def summary(f):
    """What the user approves: short lists from the step that just ended."""
    step, r = f["gate"]["step"], f["round"]
    if step == "brainstorm":
        o = f["steps"].get("spec") or {}
        lines = lambda k: [str(x) for x in o.get(k) or []][:8]
        return {"text": o.get("interpretation") or o.get("summary", ""), "features": lines("features"), "screens": lines("screens"), "findings": lines("findings"), "reply": o.get("reply") or "",
                "changes": [{"kind": "new" if x.get("kind") == "new" else "changed", "what": str(x.get("what"))} for x in o.get("changes") or [] if isinstance(x, dict)][:12], "decisions": lines("decisions")}
    if step == "plan":
        o = f["steps"].get(f"plan-{r}") or {}
        lanes = lane_tasks(f["work"])
        return {"text": o.get("summary", ""), "reply": o.get("reply") or "", "decisions": o.get("decisions") or [], "features": [t for _, lane, _ in lanes_of(f, r) for t in lanes.get(lane, [])][:12]}
    done = [v for k, v in f["steps"].items() if k.startswith((f"build-{r}-", f"fix-{r}-"))]
    bad = next((t["bad"] for t in reversed(f["trail"]) if "bad" in t), []) if step == "checks" else None
    return {"text": ("All checks pass." if not bad else "Still failing: " + ", ".join(bad)) if bad is not None else "The code is written. The checks run next.",
            "features": [v.get("summary", "") for v in done if v.get("summary")][-8:], "decisions": [d for v in done for d in v.get("decisions", [])][:8]}


def needs(s):
    """Everything that is up to the user. `now`: work is held up until they act. The rest can wait."""
    out, fs = [], s["features"]
    add = lambda kind, now, f, text, since, **k: out.append({"kind": kind, "now": now, "feature": f and f["id"], "title": f["title"] if f else "", "text": text, "since": since, **k})
    p = s["paused"]
    if p and not p.startswith(("you pressed", "Building is stopped")):
        add("program", True, None, p, None)
    for q in s["questions"]:
        f = fs.get(q["feature"])
        if q["state"] in ("open", "parked") and (not f or f["status"] != "deleted"):
            add("question", True, f, q["question"], q["deadline"], q=q, agent=q["agent"], who=title(q["agent"]))
    for f in fs.values():
        if f["status"] in ("building", "waiting") and f["gate"] and not f["gate"]["answer"]:
            g = f["gate"]
            add("approve", True, f, f"Approve the {g['step']}", g["since"], step=g["step"], sum=summary(f), agent={"brainstorm": "brainstorm", "plan": "planner"}.get(g["step"], "BE-1"))
        elif f["status"] == "failed":
            add("failed", True, f, f["note"], f["since"])
        elif f["status"] == "approved" and f["git"]["error"]:
            add("push", True, f, next(iter(f["git"]["error"].values())), f["git"]["at"])
        elif f["status"] == "approved" and not f["git"]["busy"] and (n := f["git"]["sum"]) and (n["left"] or n["local"]):
            add("save", False, f, "Approved. " + (f"{n['left']} changed files are not committed yet." if n["left"] else "Committed on this computer, not pushed yet."), f["since"])
        elif f["status"] == "approved" and f["git"]["sum"] and f["git"]["sum"]["pushed"]:
            add("merge", False, f, "Pushed. Merge it on GitLab, then mark it as merged here.", f["git"]["at"] or f["since"])
        elif f["status"] == "built":
            add("review", False, f, "Built. Try it, then approve it or ask for changes.", f["since"])
        if f["status"] != "deleted" and (new := [x for x in f["asks"] if x["state"] != "working" and not x["seen"]]):
            add("answer", False, f, new[-1]["q"], new[-1]["at"], who=new[-1]["who"], ok=new[-1]["state"] == "done")
    return sorted(out, key=lambda x: (not x["now"], x["since"] or 0))


def program_runs(s):
    """The steps the program does itself, in the same form as agent runs, so that they can be compared."""
    out = []
    for f in s["features"].values():
        for t in f["trail"]:
            if t["step"] in PROGRAM:
                end, held = t.get("end") or time.time(), t.get("held", 0)
                out.append({"task": f["id"], "agent": "program", "role": "The program (no AI)", "step": t["step"], "model": "", "at": t["at"], "ms": int(1000 * max(0, end - t["at"] - held)), "wait": 0, "cost": 0, "ok": True, "cmds": 0,
                            "tools": 0, "helpers": 0, "fails": len(t.get("bad", [])), "blocked": 0, "repeats": 0, "tok": dict.fromkeys(usage.KINDS, 0), "tokens": 0,
                            "procs": 8 if t["step"] != "setup" else 1, "part": False, "live": "end" not in t, "back": False})
    return out


def detail(f, s, logs, runs):
    """One task's screen: its path with time and tokens per step, crew, inputs, documents and history."""
    kinds = {"setup": (), "brainstorm": ("spec", "respec"), "plan": ("plan", "replan", "decide"), "build": ("build",), "checks": ("fix",), "test": ("test", "retest")}
    at = ORDER.index(place(f)) if place(f) in ORDER else -1
    steps = []
    for i, k in enumerate(ORDER):
        mine = [x for x in runs if x["step"] in kinds.get(k, ())]
        own = [t for t in f["trail"] if t["step"] in {"checks": ("checks", "fix"), "build": ("build", "baseline")}.get(k, (k,))]
        state = "done" if i < at or f["status"] in ("approved", "merged") else "now" if i == at else "next"
        if state == "now" and f["gate"] and not f["gate"]["answer"]:
            state = "you"
        if k in f["skips"]:
            state = "skipped"
        if f"{f['round']}-{k}" in f["marked"]:
            state = "done"
        elif k == "setup" and state == "done" and not f["env"]:
            state = "next"
        steps.append({"id": k, "state": state, "ms": int(1000 * sum((t.get("end") or time.time()) - t["at"] - t.get("held", 0) for t in own)), "tokens": sum(x["tokens"] for x in mine), "cost": sum(x["cost"] for x in mine),
                      "fails": sum(x["fails"] for x in mine), "agents": sorted({x["agent"] for x in mine})})
    work = Path(f["work"] or "/nonexistent")
    docs = [{"file": n, "name": t} for n, t in DOCS if (work / n).exists() and (work / n).stat().st_size > 60]
    docs += [{"file": f"lanes/{p.name}", "name": f"What {p.stem} did"} for p in sorted((work / "lanes").glob("*.md"))] if (work / "lanes").exists() else []
    return {"id": f["id"], "steps": steps, "agents": agents(f, s, logs), "inputs": f["inputs"], "gate": {**f["gate"], "sum": summary(f)} if f["gate"] and not f["gate"]["answer"] else None, "docs": docs, "runs": runs,
            "about": about(f), "asks": f["asks"], "askable": [{"name": n, "title": title(n), "memory": memory(runs, n)} for n, a in f["agents"].items() if a["session"]], "decisions": f["decisions"], "feedback": f["feedback"], "next_round": bool(f.get("next_round")), "asked": [q for q in s["questions"] if q["feature"] == f["id"]],
            "events": [e for e in s["events"] if e[18:].startswith(f["id"])], "tips": []}


def memory(runs, agent):
    """How many tokens an agent carries with it. Asking it a question means reading them all again."""
    return next((x["memory"] for x in reversed(runs) if x["agent"] == agent and x.get("memory")), 0)


def document(f, name):
    work = Path(f["work"] or "/nonexistent").resolve()
    p = (work / name).resolve()
    if p.suffix != ".md" or work not in p.parents:
        return "Not found."
    try:
        return p.read_text()[:200_000]
    except OSError:
        return "Not found."
