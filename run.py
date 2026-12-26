#!/usr/bin/env python3
"""Midas: takes the v2 requirements one at a time through
Opus brainstorm -> Opus plan -> Sonnet build -> checks -> Sonnet testing, with a local web page to talk to the agents.
Start: python3 run.py     Settings: config.json     Guide: README.md"""
import fcntl, hashlib, json, os, re, secrets, shutil, signal, subprocess, sys, threading, time, uuid
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import accounts, envs, panel, saving, services, usage
from app import URL_FILE

HERE = Path(__file__).resolve().parent
ROOT = envs.ROOT
CFG = json.loads((HERE / "config.json").read_text())
REQS = ROOT / "docs/mimir-v2-requirements.md"
STATE, REPORT = envs.DATA / "state.json", envs.DATA / "REPORT.md"
CLAUDE = "claude"
CONTINUE = "You were interrupted. Carry on from where you stopped, and finish by writing the result file as instructed."
IDLE = "Building is stopped"
LANDED = ("merged", "already_done", "deleted", None)  # nothing has to wait for these
STOPS = ("brainstorm", "plan", "build", "checks")  # after these the program can wait for the user's OK
SPEC = ('"verdict": "build" | "already_done" | "blocked", "depends_on": [], "reason": "", "interpretation": "...", "features": ["..."], "screens": ["..."], '
        '"changes": [{"kind": "new" | "changed", "what": "..."}], "findings": ["..."], "reply": ""')
# What every task carries besides its basics. stops: steps to wait after. passed: waits already OK'd. inputs: what the user adds between steps.
EXTRA = {"stops": ["brainstorm"], "passed": [], "gate": None, "inputs": [], "mail": {}, "skips": [], "trail": [], "mr": None, "asks": [],
         "git": {"busy": False, "error": {}, "links": {}, "mine": [], "msg": {}, "draft": None, "sum": None, "at": None},
         "marked": {}, "from": None}  # marked: steps the user did, by "round-step". from: where the task stands since it was last moved by hand  # mine: commits made from the page. msg: texts of undone ones
MARKS = ("brainstorm", "plan", "build", "checks", "test")  # steps the user can mark as done
NUDGE = "Your turn ended without a valid result file. Write {out} now, as valid JSON in the format given at the start."


class Stopped(Exception): pass
class Skipped(Exception): pass
class Parked(Exception): pass
class BudgetReached(Exception): pass
class StageFailed(Exception): pass


def now():
    return datetime.now().strftime("%Y-%m-%d %H:%M")


def parse_requirements(text):
    items, tier = [], None
    for line in text.splitlines():
        if m := re.match(r"## (.+?) \(\d+\)$", line):
            tier = m[1]
        elif line.startswith("## "):
            tier = None
        elif tier in CFG["tiers"] and (m := re.match(r"- \*\*(MV2-\d+) (.+?)\*\*", line)):
            items.append({"id": m[1], "title": m[2], "tier": tier, "line": line[2:]})
    return items


def stage_step(text):
    """Which step a stage belongs to."""
    for pattern, step in ((r"setting up", "setup"), (r"waiting for your OK", "you"), (r"(re)?(working the )?brainstorm", "brainstorm"), (r"(changing the )?plan", "plan"), (r"checking the untouched", "baseline"),
                          (r"building|adding your input", "build"), (r"testing|fixing \d+ failed test", "test"), (r"running lint", "checks"), (r"fixing", "fix"), (r"ordering", "triage")):
        if re.match(pattern, text):
            return step
    return "other"


def slugify(fid, title):
    words = re.sub(r"[^a-z0-9]+", "-", re.sub(r"\(.*?\)", "", title.split(":")[0]).lower()).strip("-").split("-")
    return "-".join([fid.lower(), *words[:5]]).strip("-")


def stands(f):
    """Where a task's work is, in two words for the report."""
    n = f["git"]["sum"]
    return "not committed" if not n or n["left"] else "committed, not pushed" if n["local"] else "pushed" if n["pushed"] else "no changes"


class Runner:
    def __init__(self, idle=False):
        self.lock = threading.RLock()
        self.wake = threading.Condition(self.lock)
        self.procs, self.live, self.agent_locks = {}, {}, {}
        self.logs, self.asking = {}, {}  # asking: {feature: the process answering the user's question}
        self.stack = self.try_stack = None
        self.stopping = False
        self.relaunch, self.current = False, None  # current: the feature the loop is inside right now
        self.dev = {"busy": None, "last": None}
        self.usage, self.note_id = usage.Usage(), None
        self.token = os.environ.pop("AUTOBUILD_TOKEN", None) or secrets.token_urlsafe(16)  # Stop starts it again; open windows keep working
        self.s = json.loads(STATE.read_text()) if STATE.exists() else {
            "features": {}, "order": [], "questions": [], "paused": None, "events": [], "baseline": {}, "limit": {}}
        self.phase, self.built_now, self.fail_streak = "stopped" if idle else "starting", 0, 0
        self.s["paused"] = IDLE if idle else None
        for f in self.s["features"].values():  # state written by an earlier version
            if "queued" not in f:
                last = [e[:16] for e in self.s["events"] if f"  {f['id']}" in e]
                f.update(queued=False, seen=f["status"], since=datetime.strptime(last[-1], "%Y-%m-%d %H:%M").timestamp() if last else None)
            if "stops" not in f:
                self.upgrade(f)
            for k, v in json.loads(json.dumps(EXTRA)).items():
                f.setdefault(k, v)
            for x in f["asks"]:
                if x["state"] == "working":
                    x.update(state="failed", error="The program was stopped before the answer came. Ask again.")
            g = f["git"]
            if g["busy"]:
                g.update(busy=False, error={"push": "The program was stopped during the push. Push again; what is already there is not sent twice."})
            if (g["draft"] or {}).get("state") == "working":
                g["draft"] = None
            if f["env"]:
                f["env"].setdefault("start", dict(f["env"]["bases"]))
            if f["mr"]:  # an earlier version opened merge requests itself
                g["links"] = {r: x["url"] for r, x in f["mr"].get("repos", {}).items() if x.get("open") and x.get("url")}
                f["mr"] = None
        if "triage" in self.s:
            self.s["triage"].update({k: v for k, v in json.loads(json.dumps(EXTRA)).items() if k not in self.s["triage"]})
        for f in self.s["features"].values():  # an earlier version took a change that needs no code for a failure
            if f["status"] == "failed" and f["note"] == "the plan has no lanes to build" and f["round"] and f["result"] and (f["steps"].get(f"plan-{f['round']}") or {}).get("waves") == []:
                self.unchanged(f)
        for q in self.s["questions"]:  # nobody could reply while the program was off
            if q["state"] == "open":
                q["deadline"] = max(q["deadline"], time.time() + CFG["reply_minutes"] * 60)

    def upgrade(self, f):
        """Give a task from an earlier version the new fields, without asking about work it has already moved past."""
        f.update(json.loads(json.dumps(EXTRA)))
        if "spec" in f["steps"] and (f["round"] or "plan-0" in f["steps"] or "plan-0" in f["pending"]):
            f["passed"].append("0-brainstorm")
        if f["status"] == "approved" and f.get("merged"):  # approving used to come after merging
            f["status"] = f["seen"] = "merged"
        rows = [(datetime.strptime(e[:16], "%Y-%m-%d %H:%M").timestamp(), e[18:]) for e in self.s["events"]]
        for i, (at, text) in enumerate(rows):  # how long past steps took, to the minute
            if text.startswith(f["id"] + ": ") and (step := stage_step(text[len(f["id"]) + 2:])) != "other":
                end = next((t for t, x in rows[i + 1:] if x.startswith((f["id"], "Program", "Building stopped", "Stopped"))), at)
                if end > at:
                    f["trail"].append({"step": step, "text": text[len(f["id"]) + 2:], "at": at, "end": end})

    # ---- state ----
    def save(self):
        with self.lock:
            for f in self.s["features"].values():  # when each feature last changed status, for the board's order
                if f["seen"] != f["status"]:
                    f["seen"], f["since"] = f["status"], time.time()
            tmp = STATE.with_suffix(".tmp")
            tmp.write_text(json.dumps(self.s, indent=1))
            tmp.replace(STATE)
            self.wake.notify_all()

    def event(self, text):
        with self.lock:
            self.s["events"] = (self.s["events"] + [f"{now()}  {text}"])[-200:]
            self.save()
        print(f"{now()}  {text}", flush=True)

    def alert(self, text):
        """A desktop notification, only for what cannot go on without the user. Each one replaces the last, so they never pile up."""
        n = len([x for x in panel.needs(self.s) if x["now"]])
        if self.s.get("alerts", True):
            threading.Thread(target=self.notify, args=(text + (f"\n{n} things need you in all." if n > 1 else ""),), daemon=True).start()

    def notify(self, text):
        if shutil.which("notify-send"):
            try:
                r = subprocess.run(["notify-send", "-p", "-a", "Midas", "-i", str(HERE / "midas.png"), *(["-r", self.note_id] if self.note_id else []),
                                    "Midas needs you", text], text=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=10)
                self.note_id = r.stdout.strip() or self.note_id
            except (OSError, subprocess.TimeoutExpired):
                pass

    def pause(self, why, mine=False):
        """mine: the user pressed Pause, so there is nothing to tell them."""
        self.s["paused"] = why
        self.event("Paused: " + why)
        if not mine:
            self.alert(why)

    def gate(self, f=None):
        """Every agent turn passes here: stop, skip, pause and usage limits."""
        since = None
        while True:
            with self.lock:
                if self.stopping:
                    raise Stopped()
                if f and f.get("skip"):
                    raise Skipped()
                until = self.s["limit"].get("until", 0)
                if not self.s["paused"] and time.time() >= until:
                    if since and f and f["trail"]:  # time spent held up is not the step's own time
                        e = f["trail"][-1]
                        start = max(since, e["at"], e.get("held_to", 0))
                        e["held"], e["held_to"] = e.get("held", 0) + max(0, time.time() - start), time.time()
                    return
                since = since or time.time()
                self.wake.wait(5)

    def note_limit(self, info):
        win = info.get("unifiedWindows") or {}
        with self.lock:
            self.s["limit"]["usage"] = {k: v.get("utilization") for k, v in win.items()}
            full = [v for v in win.values() if (v.get("utilization") or 0) >= CFG["pause_at_usage"]]
            rejected = info.get("status") == "rejected"
            if not rejected and time.time() < self.s["limit"].get("ignore_until", 0):
                return False
            if rejected or full:
                resets = [v["resetsAt"] for v in full if v.get("resetsAt")] or [info.get("resetsAt") or time.time() + 1800]
                until = max(resets) + 60
                if until > self.s["limit"].get("until", 0) + 60:
                    self.s["limit"]["until"] = until
                    self.event(f"Claude usage is {'used up' if rejected else 'nearly used up'}. Continuing at {datetime.fromtimestamp(until):%d %b %H:%M}.")
            return rejected

    # ---- agents ----
    def turn(self, f, name, msg, budget, pend, key):
        """Run one turn of an agent's session, resuming it if it exists."""
        a = f["agents"][name]
        errors = 0
        while True:
            self.gate(f)
            left = budget - a["cost"]
            if left <= 0.02:
                raise BudgetReached()
            r = self.launch(f, name, msg, left, pend, key)
            with self.lock:
                if self.stopping:
                    raise Stopped()
                if f.get("skip"):
                    raise Skipped()
            if r == "ok":
                return
            if r == "budget":
                raise BudgetReached()
            if r == "auth":
                self.pause("Claude is signed out. Run `claude auth login`, then press Resume.")
            elif r == "error":
                errors += 1
                if errors >= 4:
                    raise StageFailed(f"{name} could not run: {a.get('error', 'unknown error')}")
                with self.lock:
                    self.wake.wait_for(lambda: self.stopping or f.get("skip"), 30 * errors)
            if a["session"]:
                msg = CONTINUE if pend["sent"] else msg
            else:
                a["new_session"] = str(uuid.uuid4())

    def launch(self, f, name, msg, left, pend, step):
        a, env = f["agents"][name], f["env"]
        e = {k: v for k, v in os.environ.items() if not k.startswith("CLAUDE")}
        e["AUTOBUILD_WRITABLE"] = f"{env['ws']}:{f['work']}"
        settings = {"permissions": {"allow": [f"Read(/{ROOT}/**)", f"Read(/{HERE / 'browser.mjs'})", "Read(~/.claude/skills/**)", "Read(~/.claude/project-context/**)"],
                                    "deny": [f"Read(/{ROOT}/mimir-backend/.env)", f"Read(/{URL_FILE})"]},
                    "hooks": {"PreToolUse": [{"matcher": "Edit|Write|MultiEdit|NotebookEdit|Bash", "hooks": [
            {"type": "command", "command": f"python3 '{HERE / 'guard.py'}'", "timeout": 10}]}]}}
        cmd = [CLAUDE, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
               "--model", a["model"], "--permission-mode", "auto", "--permission-prompts", "none",
               "--setting-sources", "project", "--strict-mcp-config", "--settings", json.dumps(settings),
               "--max-budget-usd", f"{left:.2f}", "--add-dir", f["work"]]
        if name.split("-")[0] in ("BE", "FE", "tester"):
            cmd += ["--disallowedTools", "Agent"]
        cmd += ["--resume", a["session"]] if a["session"] else ["--session-id", a["new_session"]]
        work = Path(f["work"])
        (work / "logs").mkdir(exist_ok=True)
        with open(work / "logs" / f"{name}.jsonl", "a") as raw:
            raw.write("\n" + json.dumps({"type": "autobuild", "step": step, "at": time.time()}) + "\n")  # usage.py reads this
            p = subprocess.Popen(cmd, cwd=env["ws"], env=e, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, start_new_session=True)
            key = (f["id"], name)
            with self.lock:
                self.procs[key], self.live[key] = p, True
                a["status"] = "working"
            if self.stopping or f.get("skip"):
                envs.kill(p)
            last = [time.time()]

            def watchdog():
                while p.poll() is None:
                    if time.time() - last[0] > 45 * 60:
                        a["error"] = "silent for 45 minutes"
                        envs.kill(p)
                    time.sleep(5)
            threading.Thread(target=watchdog, daemon=True).start()
            self.send(key, msg)
            outcome, tail = "error", ""
            for line in p.stdout:
                last[0] = time.time()
                raw.write(line)
                raw.flush()
                try:
                    d = json.loads(line)
                except ValueError:
                    tail = (tail + line)[-500:]
                    continue
                t = d.get("type")
                if t == "system" and d.get("subtype") == "init":
                    a["session"] = d["session_id"]
                    self.save()
                elif t == "assistant":
                    if not pend["sent"]:
                        pend["sent"] = True
                        self.save()
                    for c in d["message"].get("content", []):
                        if c["type"] == "text" and c["text"].strip():
                            self.log(key, c["text"].strip()[:1500])
                        elif c["type"] == "tool_use":
                            i = c["input"]
                            self.log(key, "· " + c["name"] + " " + str(i.get("description") or i.get("file_path") or i.get("pattern") or i.get("query") or "")[:140])
                elif t == "rate_limit_event":
                    if self.note_limit(d.get("rate_limit_info") or {}):
                        outcome = "limit"
                elif t == "result":
                    a["cost"] = max(a["cost"], d.get("total_cost_usd") or 0)
                    text = str(d.get("result") or d.get("errors") or "")
                    if "budget" in (d.get("subtype") or ""):
                        outcome = "budget"
                    elif not d.get("is_error"):
                        outcome = "ok"
                    elif re.search(r"(?i)usage limit|rate limit|hit your .*limit|limit reached", text):
                        outcome = "limit"
                        with self.lock:
                            if self.s["limit"].get("until", 0) < time.time():
                                self.s["limit"]["until"] = time.time() + 1800
                    elif re.search(r"(?i)log ?in|authenticat|oauth", text):
                        outcome = "auth"
                    elif outcome != "limit":
                        outcome, a["error"] = "error", text[:300]
                    with self.lock:
                        self.live[key] = False
                    try:
                        p.stdin.close()
                    except OSError:
                        pass
            p.wait()
            p.stdout.close()
        if outcome == "error" and tail:
            a["error"] = tail
        with self.lock:
            self.procs.pop(key, None)
            self.live.pop(key, None)
            a["status"] = "idle"
            self.save()
        return outcome

    def send(self, key, text):
        """Give a message to a running agent; it reads it at its next step."""
        with self.lock:
            p = self.procs.get(key)
            if not p or not self.live.get(key):
                return False
            try:
                p.stdin.write(json.dumps({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}}) + "\n")
                p.stdin.flush()
                return True
            except (OSError, ValueError):
                return False

    def log(self, key, text):
        with self.lock:
            self.logs[key] = (self.logs.get(key, []) + [text])[-80:]

    def step(self, f, key, agent, model, prompt, fields="", budget=None, decider=None):
        """Run an agent until its result file says done. Finished steps are remembered, so a restart skips them."""
        with self.lock:
            if key in f["steps"]:
                return f["steps"][key]
            a = f["agents"].setdefault(agent, {"model": CFG[model], "session": None, "new_session": str(uuid.uuid4()), "cost": 0, "status": "idle"})
            alock = self.agent_locks.setdefault((f["id"], agent), threading.Lock())
        budget = budget or CFG["agent_budget_usd"]
        out_path = Path(f["work"]) / "out" / f"{agent}.json"
        out_path.parent.mkdir(exist_ok=True)

        def read():
            try:
                o = json.loads(out_path.read_text())
                return o if o.get("status") in ("done", "question", "failed") else None
            except (OSError, ValueError, AttributeError):
                return None

        with alock:
            pend, out = f["pending"].get(key), None
            if pend:  # restarted in the middle of this step
                out = read() if pend["sent"] else None
                msg = CONTINUE if pend["sent"] and a["session"] else pend["msg"]
            else:
                prompt += self.by_hand(f)
                rules = "" if a["session"] else self.fill("rules", f, out=out_path, fields=fields) + "\n\n---\n\n"
                msg = rules + prompt + (f"\n\nWrite the result file again when done. Fields besides the usual ones: {fields or 'none'}" if a["session"] else "")
                out_path.unlink(missing_ok=True)
            misses = 0
            while True:
                if out is None:
                    msg += self.extras(f, key, agent)
                    f["pending"][key] = {"msg": msg, "sent": False}
                    self.save()
                    out_path.unlink(missing_ok=True)
                    self.turn(f, agent, msg, budget, f["pending"][key], key)
                    out = read()
                    if out is None:
                        misses += 1
                        if misses > 2:
                            raise StageFailed(f"{agent} did not produce a valid result")
                        msg = NUDGE.format(out=out_path)
                        continue
                if out["status"] == "failed":
                    raise StageFailed(f"{agent}: {out.get('summary', 'failed')}")
                if out["status"] == "question":
                    qs = [q for q in out.get("questions", []) if q.get("question")]
                    answers = decider(qs) if decider else self.ask(f, agent, qs)
                    msg, out = "Answers:\n" + answers + "\n\nCarry on, then write the result file again.", None
                    continue
                with self.lock:
                    f["steps"][key] = out
                    f["pending"].pop(key, None)
                    f["decisions"] += [f"{d} ({agent})" for d in out.get("decisions", [])]
                    self.save()
                return out

    def extras(self, f, key, agent):
        """What the user wants this agent to know: input placed before this step, and messages left while it was idle."""
        step = {"spec": "brainstorm"}.get(key.split("-")[0], key.split("-")[0])
        with self.lock:
            out = f["mail"].pop(agent, [])
            for x in f["inputs"]:
                if x["before"] == step and (not x["to"] or step == "build" and x["round"] == f["round"] and agent not in x["to"]):
                    x["to"].append(agent)
                    x["round"] = f["round"]
                    out.append(x["text"])
        return "\n\nThe user added this for you. It takes precedence over the documents:\n" + "\n".join("- " + x for x in out) if out else ""

    # ---- explaining things to the user ----
    def explain(self, f, agent, text):
        """Answer a question about a task. It runs beside the building and can only read. `agent` is "reader", a cheap fresh one that
        works from the documents and the code, or one of the task's agents: then a copy of its conversation answers, and the original never knows."""
        a = f["agents"].get(agent)
        if not f["work"] or not f["env"] or not Path(f["env"]["ws"]).exists():
            return "There is nothing to ask about yet. The task has no workspace."
        if f["id"] in self.asking:
            return "Your last question is still being answered."
        if agent != "reader" and not (a and a["session"]):
            return "That agent is no longer there. Ask the reader instead."
        if self.s["limit"].get("until", 0) > time.time():
            return "Claude usage is used up for now. Ask again after the reset."
        src = None if agent == "reader" else a["session"]
        last = next((x for x in reversed(f["asks"]) if x["agent"] == agent and x["src"] == src and x["round"] == f["round"] and x["state"] == "done"), None)  # a follow-up knows what was said
        x = {"id": secrets.token_hex(3), "agent": agent, "who": "reader" if agent == "reader" else panel.title(agent), "q": text, "a": "", "at": time.time(), "round": f["round"], "src": src, "session": None, "state": "working", "error": "",
             "cost": 0, "total": 0, "ms": 0, "seen": False}
        f["asks"].append(x)
        self.asking[f["id"]] = None
        self.event(f"{f['id']}: you asked the {x['who']} a question")
        threading.Thread(target=self.answer_ask, args=(f, x, last), daemon=True).start()

    def answer_ask(self, f, x, last):
        model, session, name = (f["agents"].get(x["agent"]) or {}).get("model") or CFG["sonnet"], last["session"] if last else x["src"], f"explain-{x['agent']}"
        cmd = [CLAUDE, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--model", model, "--tools", "Read,Grep,Glob",
               "--permission-mode", "auto", "--permission-prompts", "none", "--setting-sources", "project", "--strict-mcp-config",
               "--settings", json.dumps({"permissions": {"allow": [f"Read(/{ROOT}/**)"], "deny": [f"Read(/{ROOT}/mimir-backend/.env)", f"Read(/{URL_FILE})"]}}),
               "--max-budget-usd", str(CFG.get("ask_budget_usd", 1.0) if x["agent"] == "reader" else CFG.get("ask_agent_budget_usd", 4.0)), "--add-dir", f["work"]]
        cmd += ["--resume", session] if session else ["--session-id", str(uuid.uuid4())]
        cmd += ["--fork-session"] if session and not last else []
        # A copy starts with the bill of the conversation it was copied from, so that part is taken off again.
        base = (self.usage.session(f["id"], x["src"]) or {"cost": f["agents"][x["agent"]]["cost"]}) if session and not last else None
        paid = last["total"] if last else (base or {}).get("cost", 0)
        p, timer = None, None
        try:
            work = Path(f["work"])
            (work / "logs").mkdir(exist_ok=True)
            with open(work / "logs" / f"{name}.jsonl", "a") as raw:
                raw.write("\n" + json.dumps({"type": "autobuild", "step": "explain", "at": time.time(), "base": base}) + "\n")
                with self.lock:
                    if self.stopping:
                        return
                    p = self.asking[f["id"]] = subprocess.Popen(cmd, cwd=f["env"]["ws"], env={k: v for k, v in os.environ.items() if not k.startswith("CLAUDE")}, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                                                 stderr=subprocess.STDOUT, start_new_session=True)
                timer = threading.Timer(600, envs.kill, (p,))
                timer.start()
                prompt = self.fill("explain", f, question=x["q"], known="You did part of this task yourself; answer from what you remember and check the files where you are unsure." if x["src"] else "You did not work on this task. Read what you need.")
                p.stdin.write(json.dumps({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": prompt}]}}) + "\n")
                p.stdin.flush()
                tail = ""
                for line in p.stdout:
                    raw.write(line)
                    raw.flush()
                    try:
                        d = json.loads(line)
                    except ValueError:
                        tail = (tail + line)[-300:]
                        continue
                    if d.get("type") == "system" and d.get("subtype") == "init":
                        x["session"] = d["session_id"]
                    elif d.get("type") == "rate_limit_event":
                        self.note_limit(d.get("rate_limit_info") or {})
                    elif d.get("type") == "result":
                        text = str(d.get("result") or "").strip()
                        x["total"] = d.get("total_cost_usd") or 0
                        x["cost"], x["ms"] = round(max(0, x["total"] - paid), 4), int(1000 * (time.time() - x["at"]))
                        if text and not d.get("is_error"):
                            x.update(state="done", a=text[:20000])
                        else:
                            x["error"] = "It reached its spending limit before it could answer. Ask something narrower." if "budget" in (d.get("subtype") or "") else text[:300]
                        p.stdin.close()
                p.wait()
                x["error"] = "" if x["state"] == "done" else x["error"] or tail
        except (OSError, ValueError, KeyError, IndexError) as e:
            x["error"] = f"{type(e).__name__}: {e}"[:300]
        finally:
            if timer:
                timer.cancel()
            if p and p.poll() is None:
                envs.kill(p)
            with self.lock:
                self.asking.pop(f["id"], None)
                if x["state"] == "working":
                    x.update(state="failed", error=x["error"] or "No answer came. Ask again.")
                f["spent"] += x["cost"]
                self.event(f"{f['id']}: the {x['who']} {'answered your question' if x['state'] == 'done' else 'could not answer your question'}")
                self.save()

    # ---- waiting for the user's OK between steps ----
    def checkpoint(self, f, step, change):
        """Wait after a step until the user approves it. True: go on. False: they asked for changes, and `change` has made them.
        There is no automatic yes. After reply_minutes the task is set aside, so other work can go on until they are back."""
        key = f"{f['round']}-{step}"
        if key in f["passed"]:
            return True
        with self.lock:
            g = f["gate"]
            if not g or g["key"] != key:
                if step not in f["stops"]:
                    return True
                g = f["gate"] = {"key": key, "step": step, "since": time.time(), "answer": None, "text": "", "n": sum(k.startswith(f"{key}#") for k in f["passed"])}
                self.save()
                new = True
            else:
                new = False
        if not g["answer"]:
            self.stage(f, f"waiting for your OK after the {step}")
            if new:
                self.alert(f"{f['id']} {f['title']}: the {step} is done. Read the summary and approve it.")
            self.report()
        while not g["answer"]:
            self.gate(f)
            if time.time() > g["since"] + CFG["reply_minutes"] * 60:
                raise Parked()
            with self.lock:
                if not g["answer"]:
                    self.wake.wait(5)
        if g["answer"] == "change":
            change(g["text"], g["n"])
            with self.lock:
                f["passed"].append(f"{key}#{g['n']}")  # counts the change rounds, so each has its own step name
                f["gate"] = None
                self.save()
            return False
        with self.lock:
            f["passed"].append(key)
            f["gate"] = None
            self.save()
        return True

    def answer_gate(self, f, ok, text):
        g = f["gate"]
        if not g or g["answer"]:
            return f"{f['id']} is not waiting for your OK."
        g["answer"], g["text"] = "ok" if ok else "change", text
        if ok and text:  # approved with a remark: the next step hears it
            self.add_input(f, {"brainstorm": "plan", "plan": "build", "build": "checks", "checks": "test"}[g["step"]], text)
        if f["status"] == "waiting" and not self.open_questions(f):
            f["status"], f["queued"] = "ready", True
            self.place(f, "")
        self.event(f"{f['id']}: {'you approved the ' + g['step'] if ok else 'you asked for changes to the ' + g['step']}")

    def add_input(self, f, before, text):
        f["inputs"].append({"id": secrets.token_hex(3), "before": before, "text": text, "at": time.time(), "to": [], "round": f["round"]})

    def undecided(self):
        """Tasks set aside until the user approves their summary."""
        return [f for f in self.s["features"].values() if f["status"] == "waiting" and f["gate"] and not f["gate"]["answer"]]

    def names(self, r):
        """How the records of each step begin."""
        return {"brainstorm": ["spec"], "plan": [f"plan-{r}"], "build": [f"build-{r}", f"fix-{r}-change", f"fix-{r}-input"],
                "checks": [f"fix-{r}-build", f"fix-{r}-end"], "test": [f"test-{r}", f"fix-{r}-test", f"fix-{r}-start"]}

    def redo(self, f, step, text):
        """Do a finished step, and everything after it, again. Code already written stays; the agents continue from it."""
        r, order = f["round"], ("brainstorm", "plan", "build", "checks", "test")
        if f["status"] == "building":
            return f"{f['id']} is being built. Pause it first."
        if f["status"] not in ("built", "failed", "paused", "waiting", "ready", "skipped") or step not in order or not f["env"]:
            return "That step cannot be done again now."
        if step == "brainstorm" and r:
            return "This task has already had a change round. Use 'Request a change' on its page instead."
        names = self.names(r)
        later = order[order.index(step):]
        gone = [n for s in later for n in names[s]]
        for d in (f["steps"], f["pending"]):
            for k in [k for k in d if any(k == n or k.startswith(n + "-") for n in gone)]:
                d.pop(k)
        f["passed"] = [k for k in f["passed"] if k.split("#")[0] not in [f"{r}-{s}" for s in later]]
        f["gate"] = None
        for s in later:
            f["marked"].pop(f"{r}-{s}", None)
        f["from"] = {"step": step, "at": time.time()}
        for q in self.open_questions(f):
            q["state"] = "dropped"
        if text:
            self.add_input(f, step, text)
        f["status"], f["queued"], f["skip"] = "ready", True, False
        self.adopt(f)
        self.place(f, "")
        self.event(f"{f['id']}: you sent it back to the {step}")

    # ---- steps the user did themselves ----
    def markable(self, f):
        """(why not now, {step: every step that is marked along with it}). Earlier unfinished steps always go with it."""
        r, at = f["round"], panel.place(f)
        if f["status"] not in ("ready", "building", "paused", "waiting", "failed", "skipped") or at == "review":
            return "", {}
        if self.current == f["id"]:
            return "Pause the task to mark a step as done.", {}
        if f["git"]["busy"]:
            return "It is being pushed. Wait a moment.", {}
        free = [s for s in MARKS[max(MARKS.index(at) if at in MARKS else 0, 1 if r else 0):] if s not in f["skips"] and f"{r}-{s}" not in f["marked"]]
        plan = f["steps"].get(f"plan-{r}")
        empty = plan is not None and not any(x.get("lane") for w in plan.get("waves") or [] for x in w)  # the planner found nothing to build
        out = {}
        for i, s in enumerate(free):
            if s in ("build", "checks", "test") and not (f["env"] and Path(f["env"]["ws"]).exists()):
                break
            out[s] = free[:i + 1] + (["build"] if s == "plan" and empty and "build" in free and f["env"] else [])
        return "", out

    def mark(self, f, step, text):
        """The user did this step. Nothing is started; the agents go on from the next step when the task runs again."""
        why, can = self.markable(f)
        if step not in can:
            return why or "This step cannot be marked as done now."
        r, old, was = f["round"], f["result"], f["status"]
        empty = step == "plan" and "build" in can[step]
        for s in can[step]:
            m = f["marked"][f"{r}-{s}"] = {"at": time.time(), "text": text if s == step else "", "passed": f"{r}-{s}" in f["passed"]}
            key = {"brainstorm": "spec", "plan": f"plan-{r}"}.get(s)
            if key == "spec" and (f["steps"].get("spec") or {}).get("verdict") != "build":
                m["old"] = f["steps"].get("spec")
                f["steps"]["spec"] = {"status": "done", **(m["old"] or {}), "verdict": "build"}
            elif s == "plan" and key not in f["steps"]:  # builders need something to start from
                m["old"] = None
                f["steps"][key] = {"status": "done", "waves": [[{"lane": "BE-1", "repo": envs.REPOS[0]}, {"lane": "FE-1", "repo": envs.REPOS[1]}]]}
            if not m["passed"]:
                f["passed"].append(f"{r}-{s}")
            for k in [k for k in f["pending"] if any(k == n or k.startswith(n + "-") for n in self.names(r)[s])]:
                f["pending"].pop(k)
        if f["gate"] and f["gate"]["step"] in can[step]:
            f["gate"] = None
        for q in self.open_questions(f):
            q["state"] = "dropped"
        self.adopt(f)  # they may have committed what they did
        if was == "failed":
            self.fresh_agents(f)
        if was in ("failed", "waiting", "skipped"):
            f["status"], f["queued"] = "paused", False
        if was == "failed":
            f["note"] = ""
        self.event(f"{f['id']}: you marked {' and '.join(can[step])} as done")
        rest = [s for s in MARKS[MARKS.index(can[step][-1]) + 1:] if s not in f["skips"] and f"{r}-{s}" not in f["marked"]]
        f["from"] = {"step": rest[0] if rest else "test", "at": time.time()}
        if not rest:
            f["marked"][f"{r}-{can[step][-1]}"]["result"] = {"was": old}
            self.unchanged(f) if empty and old else self.finish(f, {}, self.untested(f))
            f["queued"] = False
            if f.get("next_round"):
                self.start_round(f)

    def unmarkable(self, f, step):
        """Undo is possible until something has run since."""
        m = f["marked"].get(f"{f['round']}-{step}")
        return bool(m) and self.current != f["id"] and f["status"] in ("ready", "building", "paused", "waiting", "failed", "skipped", "built") and not any(t["at"] > m["at"] for t in f["trail"])

    def unmark(self, f, step):
        if not self.unmarkable(f, step):
            return "Work has gone on since then. Use 'Do this step again' instead."
        r = f["round"]
        for s in MARKS[MARKS.index(step):]:
            if m := f["marked"].pop(f"{r}-{s}", None):
                key = {"brainstorm": "spec", "plan": f"plan-{r}"}.get(s)
                if "old" in m:
                    f["steps"].pop(key)
                    if m["old"]:
                        f["steps"][key] = m["old"]
                if not m["passed"]:
                    f["passed"].remove(f"{r}-{s}")
                if "result" in m:
                    f["result"] = m["result"]["was"]
        if f["status"] == "built":
            f["status"] = "paused"
        f["from"] = {"step": step, "at": time.time()}
        self.event(f"{f['id']}: you took back that {step} is done")

    def by_hand(self, f):
        """What an agent must know about steps that no agent did."""
        if not f["marked"]:
            return ""
        said = [f"- {k.split('-')[1]}" + (f" (change round {k.split('-')[0]})" if k[0] != "0" else "") + (f": {m['text']}" if m["text"] else "") for k, m in f["marked"].items()]
        return (f"\n\nThe user did these steps themselves:\n" + "\n".join(said) + f"\nTheir documents may be missing, and the branch may hold work that no agent did. Look at what is there before you rely on it, and do not redo it. "
                f"Where a brief or plan is missing, work from the requirement, for your own repo only, and change nothing if nothing is needed: {f['line']}")

    def ask(self, f, agent, qs):
        """Put questions to the user. No reply in time: use the recommendation, or park the feature."""
        recs = []
        with self.lock:
            for q in qs:
                qid = hashlib.sha1(f"{f['id']}{f['round']}{agent}{q['question']}".encode()).hexdigest()[:10]
                rec = next((x for x in self.s["questions"] if x["id"] == qid), None)
                if not rec:
                    rec = {"id": qid, "feature": f["id"], "agent": agent, "question": q["question"], "why": q.get("why", ""),
                           "options": q.get("options") or [], "recommended": q.get("recommended", ""),
                           "on_timeout": q.get("on_timeout", "recommended"), "deadline": time.time() + CFG["reply_minutes"] * 60,
                           "answer": None, "state": "open"}
                    self.s["questions"].append(rec)
                recs.append(rec)
            self.save()
        if any(r["state"] == "open" for r in recs):
            self.event(f"{f['id']}: {len(recs)} question(s) for you, {CFG['reply_minutes']} minutes to reply")
            self.alert(f"{f['id']}: the {panel.title(agent)} asks: {recs[0]['question']}")
        self.report()
        while True:
            self.gate(f)
            with self.lock:
                for r in recs:
                    if r["state"] == "open" and time.time() > r["deadline"]:
                        if r["on_timeout"] == "skip" or not r["recommended"]:
                            r["state"] = "parked"
                        else:
                            r["state"], r["answer"] = "auto", r["recommended"]
                if not any(r["state"] == "open" for r in recs):
                    break
                self.wake.wait(5)
        self.save()
        if any(r["state"] == "parked" for r in recs):
            raise Parked()
        return "\n".join(f"- {r['question']}\n  {'The user did not reply in time. Go with your recommendation: ' if r['state'] == 'auto' else 'The user says: '}{r['answer']}" for r in recs)

    def fill(self, prompt, f, **kw):
        env = f.get("env") or {}
        base = {"id": f["id"], "title": f["title"], "line": f["line"], "ws": env.get("ws"), "branch": env.get("branch"),
                "base": f.get("base") or envs.BASE_REF, "work": f["work"], "root": ROOT, "here": HERE, "note": f.get("note") or "none"}
        return (HERE / "prompts" / f"{prompt}.md").read_text().format(**{**base, **kw})

    # ---- queue ----
    def new_feature(self, fid, title, tier, line):
        return {"id": fid, "title": title, "tier": tier, "line": line, "slug": slugify(fid, title), "status": "ready", "stage": "",
                "depends_on": [], "note": "", "round": 0, "feedback": [], "steps": {}, "pending": {}, "agents": {}, "decisions": [],
                "app_spend": 0, "spent": 0, "test_spent": 0, "work": None, "env": None, "result": None,
                "queued": False, "seen": "ready", "since": time.time(), **json.loads(json.dumps(EXTRA))}

    def triage(self):
        items = parse_requirements(REQS.read_text())
        t = self.s.setdefault("triage", self.new_feature("QUEUE", "Order the build queue", "", ""))
        t["work"] = t["work"] or str(STATE.parent / "queue")
        Path(t["work"]).mkdir(exist_ok=True)
        (Path(t["work"]) / "items.json").write_text(json.dumps([{k: i[k] for k in ("id", "tier", "title")} for i in items], indent=1))
        # Triage only reads, so it works from its own empty folder rather than a feature workspace.
        ws = envs.FEATURES / "QUEUE"
        ws.mkdir(parents=True, exist_ok=True)
        t["env"] = {"ws": str(ws), "branch": "none"}
        out = self.step(t, "triage", "triage", "opus", self.fill("triage", t),
                        '"queue": the ordered list described below,')
        by = {i["id"]: i for i in items}
        order = [q for q in out.get("queue", []) if q.get("id") in by]
        seen = {q["id"] for q in order}
        order += [{"id": i["id"], "status": "ready"} for i in items if i["id"] not in seen]
        with self.lock:
            for q in order:
                i = by[q["id"]]
                if i["id"] in self.s["features"]:
                    continue
                f = self.new_feature(i["id"], i["title"], i["tier"], i["line"])
                f["status"] = q.get("status") if q.get("status") in ("ready", "in_progress", "already_done") else "ready"
                f["depends_on"] = [d for d in q.get("depends_on") or [] if d in by and d != i["id"]]
                f["note"] = q.get("note", "")
                self.s["features"][i["id"]] = f
                self.s["order"].append(i["id"])
            self.save()
        self.event(f"Queue ready: {len(order)} features")

    def landed(self, f):
        return f.get("status") in LANDED

    def unmet(self, f):
        """Features that must land before this one, and are not usable yet."""
        fs = self.s["features"]
        open_ = [d for d in f["depends_on"] if not self.landed(fs.get(d, {}))]
        if CFG["local_commits"] and len(open_) == 1 and fs[open_[0]]["status"] in ("built", "approved"):
            return []  # build on top of that branch
        return open_

    def next_feature(self, backlog=True):
        """What was started comes first, then the user's queue, then (if allowed) the backlog in its own order."""
        with self.lock:
            fs = [self.s["features"][i] for i in self.s["order"]]
            for f in fs:  # finish what was started first
                if f["status"] == "building":
                    return f
            can = [f for f in fs if f["status"] == "ready" and not self.unmet(f)]
            if self.full():  # don't pile up summaries nobody has read
                can = [f for f in can if f.get("now") or "brainstorm" not in f["stops"] or "0-brainstorm" in f["passed"] or f["gate"]]
            return next((f for f in can if f["queued"]), None) or (can[0] if can and backlog else None)

    def full(self):
        cap = CFG.get("max_waiting_approvals", 3)
        return bool(cap and len(self.undecided()) >= cap)

    # ---- one feature ----
    def close_trail(self, f):
        if f["trail"] and "end" not in f["trail"][-1]:
            f["trail"][-1]["end"] = time.time()

    def stage(self, f, text):
        f["stage"] = text
        self.close_trail(f)
        f["trail"] = (f["trail"] + [{"step": stage_step(text), "text": text, "at": time.time()}])[-200:]
        self.phase = f"{f['id']}: {text}"
        self.event(self.phase)

    def judged(self, f, spec):
        """True when the brainstorm found that there is nothing to build now."""
        if spec.get("verdict") not in ("already_done", "blocked"):
            return False
        deps = [d for d in spec.get("depends_on", []) if d in self.s["features"] and d != f["id"]]
        f["note"] = spec.get("reason") or spec.get("summary", "")
        if spec["verdict"] == "already_done":
            f["status"] = "already_done"
        elif any(not self.landed(self.s["features"][d]) for d in deps):  # comes back by itself once those are merged
            f["depends_on"] = sorted({*f["depends_on"], *deps})
            f["status"] = "ready"
            f["steps"].pop("spec")
        else:
            f["status"] = "failed"
        if envs.discard(f["env"]):
            f["env"] = None
        self.fresh_agents(f)
        self.event(f"{f['id']}: {spec['verdict'].replace('_', ' ')}. {f['note']}")
        return True

    def build(self, f):
        f["status"] = "building"
        f.pop("now", None)
        r = f["round"]
        if not f["env"]:
            if shutil.disk_usage(envs.DATA).free < CFG["min_free_disk_gb"] * 1e9:
                self.pause("Low disk space. Merge finished features or free some space, then press Resume.")
                self.gate(f)
            self.stage(f, "setting up branch, database and dependencies")
            out = envs.sh(["bash", ROOT / ".claude/skills/mimir-build/scripts/new_work_item.sh", "feature", f["slug"]],
                          env={"CLAUDE_PROJECT_DIR": str(ROOT)}) if not f["work"] else f["work"]
            f["work"] = out.strip().splitlines()[-1]
            deps = [d for d in f["depends_on"] if self.s["features"].get(d, {}).get("status") in ("built", "approved") and not self.landed(self.s["features"][d])]
            f["base"] = self.s["features"][deps[0]]["env"]["branch"] if deps else None
            f["env"] = envs.create(f["id"], f["slug"], f["base"])
            self.save()
        env = f["env"]
        mine = lambda step: f"{r}-{step}" in f["marked"]  # the user did it, so it is passed over
        if r == 0 and not mine("brainstorm"):
            self.stage(f, "brainstorm (Opus)")
            spec = self.step(f, "spec", "brainstorm", "opus", self.fill("spec", f), SPEC)

            def respec(text, n):
                self.stage(f, "reworking the brainstorm (Opus)")
                f["steps"]["spec"] = self.step(f, f"spec-{n + 1}", "brainstorm", "opus", "The user read your summary and replies below. Where they ask something, answer it in `reply`. Where they want "
                                               f"something changed, update `{f['work']}/brief.md` and `decisions.md` and the summary fields to match. Then they decide again.\n\n" + text, SPEC)
            while True:
                if self.judged(f, f["steps"].get("spec") or spec):
                    return
                if self.checkpoint(f, "brainstorm", respec):
                    break
        if not mine("plan"):
            self.stage(f, "plan (Opus)")
        note = "" if r == 0 else ("This feature was already built (see the earlier plan and `git diff origin/development`). The user now asks for this change; "
                                  "update the documents and plan only what is needed:\n" + f["feedback"][-1])
        waves_field = '"waves": [[{"lane": "BE-1", "repo": "mimir-backend"}]], "reply": ""'
        self.step(f, f"plan-{r}", "planner", "opus", self.fill("plan", f, note=note), waves_field)

        def replan(text, n):
            self.stage(f, "changing the plan (Opus)")
            f["steps"][f"plan-{r}"] = self.step(f, f"plan-{r}-{n + 1}", "planner", "opus", "The user read the plan and replies below. Answer questions in `reply`, and change plan.md where they ask for it. "
                                                "Then give the full list of waves again.\n\n" + text, waves_field)
        while not self.checkpoint(f, "plan", replan):
            pass
        plan = f["steps"][f"plan-{r}"]
        waves = [[x for x in w if x.get("repo") in envs.REPOS and x.get("lane")] for w in plan.get("waves", [])]
        if not any(waves) and not mine("build"):
            if r and f["result"]:
                return self.unchanged(f)
            raise StageFailed("the plan has no lanes to build")
        base_key = f.setdefault("baseline_key", "|".join(envs.start(env, x) for x in envs.REPOS))
        if base_key not in self.s["baseline"] and r == 0 and not mine("build") and not any(envs.changed(env, whole=True).values()):
            self.stage(f, "checking the untouched code first, for comparison")
            already = envs.checks(env, lambda: self.stopping or f.get("skip"))
            self.gate(f)
            self.s["baseline"][base_key] = already
            if already:
                self.event("Already failing on development, so not counted against this feature: " + "; ".join(f"{k} ({v[0][:120] if v else ''})" for k, v in already.items()))
            self.save()
        # A stable id per lane: "BE-1" builds in round 0, "BE-1-r2" in round 2. Fixes go back to the same agent.
        lanes = {}
        for i, wave in enumerate(waves):
            names = [x["lane"] + (f"-r{r}" if r else "") for x in wave]
            if not mine("build"):
                self.stage(f, "building (Sonnet): " + ", ".join(names))
            jobs = []
            for x, name in zip(wave, names):
                name = ("BE-" if x["repo"] == envs.REPOS[0] else "FE-") + re.sub(r"^(BE|FE)-?", "", name)
                lanes[x["repo"]] = name
                jobs.append(lambda x=x, name=name: self.step(
                    f, f"build-{r}-{i}-{name}", name, "sonnet", self.fill("build", f, lane=x["lane"], repo=x["repo"]),
                    decider=lambda qs: self.decide(f, qs)))
            if not mine("build"):
                self.parallel(jobs)
                envs.assert_untouched(env)

        def rework(tag):
            return lambda text, n: self.everyone(f, lanes, f"{r}-{tag}-{n}", text)
        while not self.checkpoint(f, "build", rework("change")):
            pass
        for x in [x for x in f["inputs"] if x["before"] == "checks" and x["round"] == r and not mine("checks")]:
            self.everyone(f, lanes, f"{r}-input-{x['id']}", x["text"])
            x["to"] = sorted(lanes.values())
        skipped = "checks" in f["skips"] or mine("checks")
        left = {} if skipped else self.check_and_fix(f, lanes, f"{r}-build")
        while not self.checkpoint(f, "checks", rework("change-late")):
            left = {} if skipped else self.check_and_fix(f, lanes, f"{r}-build-again{len(f['passed'])}")
        test = {"fixed": False, "out": self.untested(f)} if "test" in f["skips"] or mine("test") else self.test(f, lanes, r)
        if test["fixed"] and not skipped:
            left = self.check_and_fix(f, lanes, f"{r}-end")
        envs.assert_untouched(env)
        self.finish(f, left, test["out"])

    def unchanged(self, f):
        """The user asked for a change and the planner found that no code has to change. The last results still hold; its answer goes to the user."""
        plan = f["steps"][f"plan-{f['round']}"]
        f["result"] = {**f["result"], "answer": plan.get("reply") or plan.get("summary") or "Nothing had to change."}
        f["status"], f["stage"], f["note"] = "built", "", ""
        self.event(f"{f['id']}: your change needed no code. Read the planner's answer, then review the task")

    def untested(self, f):
        """The test result when no agent tested it."""
        return {} if f"{f['round']}-test" in f["marked"] else {"incomplete": "you chose to skip testing"}

    def finish(self, f, left, tested):
        """Every step is behind it: write down how it went and hand it to the user."""
        env, by = f["env"], [s for s in ("checks", "test") if f"{f['round']}-{s}" in f["marked"]]
        f["result"] = {"checks": {k: v[:5] for k, v in left.items()}, "test": tested, "files": envs.changed(env, whole=True), "finished": now(), "by": by, **({"unchecked": True} if "checks" in f["skips"] or "checks" in by else {})}
        if CFG["local_commits"]:
            envs.commit(env, f"feat: {f['title']} ({f['id']})\n\nCo-Authored-By: Claude <noreply@anthropic.com>")
        f["status"], f["stage"] = "built", ""
        ok = not left and not tested.get("failed") and not tested.get("incomplete")
        self.event(f"{f['id']} {f['title']}: built{'' if ok else ', with open problems'}. Ready for your review.")

    def parallel(self, jobs):
        errs = []

        def go(j):
            try:
                j()
            except BaseException as e:
                errs.append(e)
        ts = [threading.Thread(target=go, args=(j,)) for j in jobs]
        [t.start() for t in ts]
        [t.join() for t in ts]
        for kind in (Stopped, Skipped):  # these win over ordinary failures
            for e in errs:
                if isinstance(e, kind):
                    raise e
        if errs:
            raise errs[0]

    def decide(self, f, qs):
        """A builder is stuck: the Opus planner settles it, and asks the user only if it must."""
        text = "\n".join(f"- {q['question']} Options: {q.get('options')}. Builder recommends: {q.get('recommended')}" for q in qs)
        key = "decide-" + hashlib.sha1(text.encode()).hexdigest()[:8]
        out = self.step(f, key, "planner", "opus", "A builder needs a decision. Settle it, update plan.md and decisions.md if they change, "
                        "and put the full answer for the builder in `answer`.\n" + text, '"answer": "..."')
        return out.get("answer") or out.get("summary", "Use your recommendation.")

    def fix(self, f, lanes, key, repo, text):
        name = lanes.get(repo)
        if not name:  # the plan did not touch this repo; give it a builder now
            name = ("BE" if repo == envs.REPOS[0] else "FE") + "-fix"
            lanes[repo] = name
        self.step(f, f"fix-{key}-{repo}", name, "sonnet",
                  f"Fix these problems in `{repo}` (plan: `{f['work']}/plan.md`). Fix causes; do not weaken tests or checks.\n\n{text}",
                  decider=lambda qs: self.decide(f, qs))

    def everyone(self, f, lanes, key, text):
        """Hand the user's words to the builders of both repos."""
        self.stage(f, "adding your input: " + (", ".join(lanes.values()) or "both repos"))
        self.parallel([lambda repo=repo: self.fix(f, lanes, key, repo, "The user asks for this. If nothing in it concerns this repo, change nothing and say so.\n" + text) for repo in list(lanes) or envs.REPOS])
        envs.assert_untouched(f["env"])

    def check_and_fix(self, f, lanes, tag):
        env = f["env"]
        base = self.s["baseline"].get(f["baseline_key"], {})
        for n in range(CFG["fix_rounds"] + 1):
            self.stage(f, "running lint, tests and builds (no AI)")
            bad = envs.new_failures(envs.checks(env, lambda: self.stopping or f.get("skip")), base)
            f["trail"][-1]["bad"] = sorted(bad)
            self.gate(f)  # stopped or skipped meanwhile: these results mean nothing
            if not bad or n == CFG["fix_rounds"]:
                return bad
            self.stage(f, "fixing: " + ", ".join(bad))
            jobs = []
            for repo, side in zip(envs.REPOS, ("backend", "frontend")):
                mine = {k: v for k, v in bad.items() if k.startswith(side)}
                if mine:
                    text = "\n\n".join(f"### {k}\n" + "\n".join(v[:40]) for k, v in mine.items())
                    jobs.append(lambda repo=repo, text=text: self.fix(f, lanes, f"{tag}-{n}", repo, text))
            self.parallel(jobs)
            envs.assert_untouched(env)

    def test(self, f, lanes, r):
        """Local testing by Sonnet. The budget covers Claude and Mimir's own AI calls together."""
        env, total = f["env"], CFG["test_budget_usd"]
        share = total * CFG["test_budget_claude_share"]
        name = "tester" + (f"-r{r}" if r else "")
        # Aim a little under the cap: a turn that has begun can finish slightly over.
        left = share * 0.9 - f["test_spent"] - sum(a["cost"] for n, a in f["agents"].items() if n.startswith("tester") and n != name)
        if left < 0.15 or f["app_spend"] >= total - share:
            return {"fixed": False, "out": {"incomplete": f"the ${total:.2f} testing budget for this feature was already used; test this change by hand"}}
        fixed, out = False, {"incomplete": "testing did not run"}
        for n in range(CFG["fix_rounds"] + 1):
            self.stage(f, "testing locally (Sonnet)")
            try:
                self.stack = envs.Stack(env, "test").start()
            except envs.EnvError as e:
                out = {"incomplete": str(e)[-600:]}
                if n == CFG["fix_rounds"]:
                    break
                self.fix(f, lanes, f"{r}-start-{n}", envs.REPOS[0], str(e))
                fixed = True
                continue
            done = threading.Event()
            watch = threading.Thread(target=self.watch_spend, args=(f, name, total - share, done), daemon=True)
            watch.start()
            try:
                prompt = self.fill("test", f, budget=f"{left:.2f}", ai=f"{total - share - f['app_spend']:.2f}", web=f"http://localhost:{self.stack.web}", api=f"http://localhost:{self.stack.api}/api/v1") \
                    if n == 0 else "The failures were worked on. Run the failed cases again, update test_cases.md, and report the totals for all cases."
                out = self.step(f, f"test-{r}-{n}", name, "sonnet", prompt,
                                '"passed": 0, "failed": 0, "manual": 0, "failures": [{"repo": "...", "case": "...", "detail": "..."}]', budget=left)
            except BudgetReached:
                try:  # keep whatever it had already reported
                    out = json.loads((Path(f["work"]) / "out" / f"{name}.json").read_text())
                except (OSError, ValueError):
                    pass
                out = {**out, "incomplete": f"stopped at the ${total:.2f} testing budget"}
                f["pending"].pop(f"test-{r}-{n}", None)
                break
            finally:
                done.set()
                watch.join()
                self.stack.stop()
                self.stack = None
            fails = [x for x in out.get("failures") or [] if x.get("repo") in envs.REPOS]
            if not fails or n == CFG["fix_rounds"]:
                break
            self.stage(f, f"fixing {len(fails)} failed test case(s)")
            for repo in envs.REPOS:
                mine = [x for x in fails if x["repo"] == repo]
                if mine:
                    self.fix(f, lanes, f"{r}-test-{n}", repo, "\n".join(f"- {x.get('case')}: {x.get('detail')}" for x in mine))
                    fixed = True
        return {"out": out, "fixed": fixed}

    def watch_spend(self, f, name, cap, done):
        try:
            start = envs.ai_spend(f["env"]) - f["app_spend"]
            ended = False
            while not ended:
                ended = done.wait(15)
                f["app_spend"] = envs.ai_spend(f["env"]) - start
                if not ended and f["app_spend"] > cap:
                    self.stack.stop()
                    self.send((f["id"], name), "Mimir's AI allowance for testing is used up, so the test services are now off. Finish test_cases.md and the result file with what you have.")
                    self.event(f"{f['id']}: test AI allowance used (${f['app_spend']:.2f})")
                    return
        except Exception as e:
            self.event(f"{f['id']}: could not read test AI spend ({str(e)[:100]})")

    # ---- main loop ----
    def loop(self):
        try:
            self.gate()
            if not self.s.get("triage", {}).get("steps"):
                self.phase = "ordering the queue (Opus)"
                self.event(self.phase)
                self.triage()
            while True:
                self.gate()
                cap = CFG["max_features_per_run"]  # limits what the program picks itself, not what the user queued
                full, auto = bool(cap and self.built_now >= cap), self.s.get("auto", True)
                f = self.next_feature(auto and not full)
                if not f:
                    self.phase = (f"waiting: {len(self.undecided())} summaries need your OK before more tasks are brainstormed" if self.full()
                                  else f"done: reached the limit of {cap} feature(s) for this run (max_features_per_run). Tasks you queue still run" if full
                                  else "waiting: the queue is empty and the backlog is set not to run by itself" if not auto
                                  else "waiting: nothing can be built until you review, merge or answer something")
                    self.report()
                    with self.lock:
                        self.wake.wait(10)
                    continue
                self.one(f)
        except Stopped:
            pass
        except Exception as e:
            self.pause(f"Midas hit a problem and stopped: {type(e).__name__}: {str(e)[:300]}. Restart it to continue.")
            raise

    def one(self, f):
        with self.lock:
            if f["status"] not in ("ready", "building"):  # moved by the user a moment ago
                return
            self.current = f["id"]
        try:
            self.build(f)
            self.fail_streak = 0
            if f["status"] == "built":
                self.built_now += not f["queued"]
                f["queued"] = False
        except Parked:
            f["status"] = "waiting"
            self.event(f"{f['id']}: set aside until you answer. Moving on.")
        except Skipped:
            self.halted(f)
        except Stopped:
            raise
        except Exception as e:
            if self.stopping:
                raise Stopped() from e
            if f.get("skip"):  # it broke because it was being stopped
                return self.halted(f)
            f["status"], f["queued"], f["note"] = "failed", False, ("stopped at its budget" if isinstance(e, BudgetReached) else f"{e}"[-600:] or type(e).__name__)
            self.event(f"{f['id']}: failed during {f['stage']}. {f['note'][:200]}")
            self.alert(f"{f['id']} {f['title']}: failed. Look at it and try again, or drop it.")
            self.fail_streak += 1
            if self.fail_streak >= 3:
                self.fail_streak = 0
                self.pause("Three features failed in a row. Look at the report, then press Resume.")
        finally:
            if self.stack:
                self.stack.stop()
                self.stack = None
            with self.lock:
                self.current = None
                self.close_trail(f)
                if f.get("skip") == "delete":  # asked for just as it finished
                    f["was"], f["status"] = f["status"], "deleted"
                f["skip"] = False
                if f.get("next_round") and f["status"] in ("built", "failed"):
                    self.start_round(f)
                self.save()
            self.report()

    def fresh_agents(self, f):
        f["spent"] += sum(a["cost"] for a in f["agents"].values())
        f["test_spent"] += sum(a["cost"] for n, a in f["agents"].items() if n.startswith("tester"))
        f["agents"], f["pending"] = {}, {}

    # ---- choosing tasks ----
    def halt(self, f, how):
        """Stop the feature being built. `how` says what becomes of it: hold, delete or skip."""
        f["skip"] = how
        if self.current != f["id"]:  # nothing is running yet: building is stopped, or has not got to it
            return self.halted(f)
        procs = [p for k, p in self.procs.items() if k[0] == f["id"]] + list(envs.RUNNING)
        threading.Thread(target=lambda: [envs.kill(p) for p in procs], daemon=True).start()

    def halted(self, f):
        how, f["skip"], f["queued"] = f.get("skip"), False, False
        f["status"] = {"hold": "paused", "delete": "deleted"}.get(how, "skipped")
        f["was"] = "paused"
        self.event(f"{f['id']}: " + {"hold": "paused by you. It continues from the same point", "delete": "deleted by you"}.get(how, "skipped"))

    def place(self, f, after):
        """Move within the order: behind the task `after`, to the very front (""), or to the end (None)."""
        o = self.s["order"]
        if after == f["id"]:
            return
        o.remove(f["id"])
        o.insert(0 if after == "" else o.index(after) + 1 if after in o else len(o), f["id"])

    def put(self, f, to, after=None):
        """Put a task in the queue or the backlog. Returns the reason if that cannot be done."""
        st = f["status"]
        if st == "building":
            return f"{f['id']} is being built. Pause it first."
        if st in ("built", "merged", "approved"):
            return f"{f['id']} is already built. Use 'Request a change' on its page to have it worked on again."
        if st == "waiting":
            return f"{f['id']} is waiting for your {'OK on its summary' if f['gate'] else 'answer to its question'}."
        if st in ("skipped", "failed"):  # retry with new agents; finished steps are kept
            self.fresh_agents(f)
        if f["steps"].get("spec", {}).get("verdict") not in (None, "build"):  # it said "already done" or "blocked": ask afresh
            for k in [k for k in f["steps"] if k.split("-")[0] == "spec"]:
                f["steps"].pop(k)
            f["passed"], f["gate"] = [], None
        if st == "already_done":
            f["note"] = (f["note"] + "\nUser: build this anyway; work out what is still missing.").strip()
        for q in self.open_questions(f):  # its clock did not count while the task was on hold
            q["deadline"] = max(q["deadline"], time.time() + CFG["reply_minutes"] * 60)
        if st != "ready":
            self.adopt(f)
        f["status"], f["skip"], f["queued"] = "ready", False, to == "queue"
        self.place(f, "" if to == "backlog" and after is None else after)

    def start(self, f, force):
        """Build this one now. Whatever is being built is put on hold."""
        waits = self.unmet(f)
        if waits and not force:
            return f"{f['id']} waits for {', '.join(waits)}."
        if why := self.put(f, "queue", ""):
            return why
        f["depends_on"] = [d for d in f["depends_on"] if d not in waits]
        f["now"] = True
        for cur in self.s["features"].values():
            if cur["status"] == "building":
                self.halt(cur, "hold")
        self.s["paused"] = None
        self.event(f"{f['id']}: started by you")

    def organise(self, kind, f, d):
        """One of the board's moves on one task. Returns the reason if it is not possible."""
        st = f["status"]
        if kind == "start":
            return self.start(f, d.get("force"))
        if kind in ("queue", "backlog"):
            return self.put(f, kind, d.get("after"))
        if kind == "hold":
            if st == "building":
                self.halt(f, "hold")
            elif st in ("ready", "waiting"):
                f["status"], f["queued"] = "paused", False
            else:
                return f"{f['id']} is not running or waiting to run."
        elif kind == "delete":
            if st == "building":
                self.halt(f, "delete")
            elif st != "deleted":
                f["was"], f["status"], f["queued"] = st, "deleted", False
        elif kind == "approve":
            if st not in ("built", "in_progress"):
                return f"{f['id']} is already merged." if st in ("merged", "already_done") else f"{f['id']} is not finished yet."
            f["before"], f["status"] = st, "approved"
            self.event(f"{f['id']}: approved by you")
        elif kind == "merged":
            if st != "approved":
                return f"Approve {f['id']} first." if st in ("built", "in_progress") else f"{f['id']} is not approved yet."
            if f["git"]["busy"]:
                return f"{f['id']} is being pushed. Wait a moment."
            f["status"], f["git"]["error"] = "merged", {}
            self.event(f"{f['id']}: marked by you as merged to development")
            if f["env"] and f["id"] != self.s.get("active"):
                threading.Thread(target=envs.slim, args=(f["env"],), daemon=True).start()
        elif kind == "reopen" and st in ("approved", "merged"):
            if f["git"]["busy"]:
                return f"{f['id']} is being pushed. Wait a moment."
            f["status"] = "approved" if st == "merged" else f.get("before") or "built"
            self.event(f"{f['id']}: reopened by you")
        elif kind == "stops":  # where to wait for the user, and what to leave out
            f["stops"] = [x for x in STOPS if x in d.get("stops", f["stops"])]
            f["skips"] = [x for x in ("checks", "test") if x in d.get("skips", f["skips"])]
        elif kind == "input":
            text, before = str(d.get("text") or "").strip(), d.get("before")
            if not text or before not in ("brainstorm", "plan", "build", "checks", "test"):
                return "Type something first."
            self.add_input(f, before, text)
            self.event(f"{f['id']}: you added input before the {before} step")
        elif kind == "uninput":
            f["inputs"] = [x for x in f["inputs"] if x["id"] != d.get("id") or x["to"]]
        elif kind == "redo":
            return self.redo(f, d.get("step"), str(d.get("text") or "").strip())
        elif kind == "mark":
            return self.mark(f, d.get("step"), str(d.get("text") or "").strip())
        elif kind == "unmark":
            return self.unmark(f, d.get("step"))
        elif kind == "restore" and st == "deleted":
            f["status"] = f.get("was") or "ready"

    # ---- committing and pushing ----
    def busy_git(self, f, push=False):
        """Why the task cannot be committed (or pushed) now, or "" if it can."""
        if not f["env"] or not Path(f["env"]["ws"]).exists():
            return "This task was not built here, so there is nothing to commit."
        if f["git"]["busy"]:
            return "It is being pushed. Wait a moment."
        if self.current == f["id"] or f["status"] in ("building", "ready", "waiting"):
            return "Agents are working on this task, or about to. Pause it first."
        if push and f["status"] != "approved":
            return "Approve the task first. Only approved work is pushed."
        return "" if f["status"] in ("built", "approved", "failed", "paused", "skipped") else "There is nothing to commit in this task now."

    def look(self, f):
        """Where the task's work stands in git. Also refreshes the figures on the board."""
        try:
            st = saving.status(f)
        except (envs.EnvError, OSError, subprocess.TimeoutExpired, KeyError) as e:
            print(f"{f['id']}: git status: {e}", flush=True)
            return None
        f["git"]["sum"] = saving.tally(st)
        if not f["git"]["busy"]:  # a push that failed here may have been finished in a terminal
            waiting = {r for r, x in st.items() if any(not c["pushed"] for c in x["commits"])}
            for k in [k for k in f["git"]["error"] if k not in waiting and not (k == "push" and waiting)]:
                f["git"]["error"].pop(k)
                if k in st:
                    st[k]["error"] = ""
        return st

    def plain(self, f, repo, st):
        """A message to start from when nobody drafts one."""
        kind = "feat" if f["status"] in ("built", "approved") else "wip"
        return f["git"]["msg"].get(repo) or f"{kind}: {'update ' if st[repo]['commits'] else ''}{f['title']} ({f['id']})"

    def changes(self, fid):
        """What the commit window shows."""
        f = self.s["features"][fid]
        if why := self.busy_git(f):
            return {"error": why}
        try:
            st = saving.status(f)
            return {"repos": {r: {**saving.pending(f["env"], r), "message": self.plain(f, r, st)} for r in envs.REPOS if st[r]["left"] or st[r]["out"]}, "branch": f["env"]["branch"]}
        except (envs.EnvError, OSError, subprocess.TimeoutExpired) as e:
            return {"error": f"{e}"[-600:]}

    def commit(self, f, repos):
        """Commit what the user ticked, with the text they saw. Stays on this computer."""
        if why := self.busy_git(f):
            return why
        repos = {r: x for r, x in repos.items() if r in envs.REPOS and x.get("files")}
        if not repos:
            return "Tick at least one file."
        if any(not str(x.get("message") or "").strip() for x in repos.values()):
            return "Write a message first."
        done, bad = [], []
        for repo, x in repos.items():
            try:
                f["git"]["mine"].append(saving.commit(f["env"], repo, x["files"], str(x["message"]), x.get("print")))
                f["git"]["msg"].pop(repo, None)
                done.append(repo)
            except (envs.EnvError, OSError, subprocess.TimeoutExpired) as e:
                bad.append(f"{repo}: {e}")
        if done:
            f["git"]["at"], f["git"]["draft"] = time.time(), None
            self.event(f"{f['id']}: you committed the changes in {' and '.join(done)}")
        self.look(f)
        return (f"{' and '.join(done)} is committed. " if done and bad else "") + " ".join(bad) or None

    def undo(self, f, repo, sha):
        if why := self.busy_git(f):
            return why
        try:
            f["git"]["msg"][repo] = saving.undo(f["env"], repo, sha, f["git"]["mine"])
        except (envs.EnvError, OSError, subprocess.TimeoutExpired, KeyError) as e:
            return f"{e}"
        f["git"]["mine"].remove(sha)
        f["git"]["error"].pop(repo, None)
        self.event(f"{f['id']}: you undid the last commit in {repo}. Its changes are still there")
        self.look(f)

    def push(self, f, shas):
        """Send the commits the user confirmed to the task's branch on GitLab."""
        if why := self.busy_git(f, push=True):
            return why
        try:
            if not shas or any(r not in envs.REPOS or saving.head(f["env"], r) != sha for r, sha in shas.items()):
                return "The commits changed since you opened this. Look again before you push."
        except (envs.EnvError, OSError, subprocess.TimeoutExpired) as e:
            return f"{e}"
        g = f["git"]
        g["busy"], g["error"] = True, {}
        self.event(f"{f['id']}: pushing {' and '.join(shas)}, as you confirmed")

        def go():
            for repo, sha in shas.items():
                try:
                    if link := saving.push(f["env"], repo, sha):
                        g["links"][repo] = link
                except Exception as e:
                    g["error"][repo] = f"{e}"[-900:] or type(e).__name__
            self.look(f)
            with self.lock:
                g["busy"], g["at"] = False, time.time()
                self.event(f"{f['id']}: " + (f"the push did not work for {' and '.join(g['error'])}" if g["error"] else "pushed. Merge it on GitLab, then mark it as merged"))
            if g["error"]:
                self.alert(f"{f['id']}: the push did not go through. Try again from the task.")
        threading.Thread(target=go, daemon=True).start()

    def draft(self, f, repos):
        """Have a small model write the messages. It gets the changes as text and has no tools."""
        if why := self.busy_git(f):
            return why
        repos = {r: x for r, x in repos.items() if r in envs.REPOS and x}
        if not repos:
            return "Tick at least one file."
        if (f["git"]["draft"] or {}).get("state") == "working":
            return "A draft is already being written."
        if self.s["limit"].get("until", 0) > time.time():
            return "Claude usage is used up for now. Write the message yourself, or try again after the reset."
        x = f["git"]["draft"] = {"state": "working", "text": {}, "error": "", "cost": 0}
        threading.Thread(target=self.write_draft, args=(f, x, repos), daemon=True).start()

    def write_draft(self, f, x, repos):
        key, p, timer = f["id"] + ":draft", None, None
        try:
            env, work = f["env"], Path(f["work"])
            recent = "\n".join(f"  {s}" for r in repos for s in saving.git(env, r, "log", "-8", "--no-merges", "--format=%s", envs.start(env, r)).splitlines())
            prompt = self.fill("commit", f, about=panel.about(f), recent=recent, repos=", ".join(repos), changes="\n\n".join(f"=== {r}\n{saving.digest(env, r, files)}" for r, files in repos.items()))
            cmd = [CLAUDE, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--model", CFG.get("draft_model", "claude-haiku-5-5"), "--tools", "", "--permission-prompts", "none",
                   "--setting-sources", "project", "--strict-mcp-config", "--max-budget-usd", str(CFG.get("draft_budget_usd", 0.25)), "--session-id", str(uuid.uuid4())]
            (work / "logs").mkdir(exist_ok=True)
            with open(work / "logs" / "draft.jsonl", "a") as raw:
                raw.write("\n" + json.dumps({"type": "autobuild", "step": "draft", "at": time.time()}) + "\n")
                raw.flush()
                with self.lock:
                    if self.stopping:
                        return
                    p = self.asking[key] = subprocess.Popen(cmd, cwd=work, env={k: v for k, v in os.environ.items() if not k.startswith("CLAUDE")}, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                                            stderr=subprocess.STDOUT, start_new_session=True)
                timer = threading.Timer(120, envs.kill, (p,))
                timer.start()
                p.stdin.write(json.dumps({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": prompt}]}}) + "\n")
                p.stdin.flush()
                for line in p.stdout:
                    raw.write(line)
                    try:
                        d = json.loads(line)
                    except ValueError:
                        continue
                    if d.get("type") == "rate_limit_event":
                        self.note_limit(d.get("rate_limit_info") or {})
                    elif d.get("type") == "result":
                        x["cost"] = d.get("total_cost_usd") or 0
                        x["text"] = {} if d.get("is_error") else {r: m for r, m in saving.drafts(str(d.get("result") or "")).items() if r in repos}
                        x["error"] = "" if x["text"] else str(d.get("result") or "")[:200] if d.get("is_error") else "The draft could not be read."
                        p.stdin.close()
                p.wait()
        except (envs.EnvError, OSError, ValueError, KeyError, subprocess.TimeoutExpired) as e:
            x["error"] = f"{e}"[:300]
        finally:
            if timer:
                timer.cancel()
            if p and p.poll() is None:
                envs.kill(p)
            with self.lock:
                self.asking.pop(key, None)
                x["error"] = "" if x["text"] else x["error"] or "No draft came. Try again, or write it yourself."
                x["state"] = "done" if x["text"] else "failed"
                f["spent"] += x["cost"]
                self.save()

    def add(self, d):
        title = " ".join(str(d.get("title") or "").replace("*", "").split())[:140]
        text = " ".join(str(d.get("text") or "").split())
        if not title:
            return "Give the task a title."
        n = 1 + max([int(i[4:]) for i in self.s["features"] if i.startswith("ADD-")], default=0)
        fid, tier = f"ADD-{n:03d}", d["tier"] if d.get("tier") in CFG["tiers"] else CFG["tiers"][0]
        self.s["features"][fid] = f = self.new_feature(fid, title, tier, f"**{fid} {title}** {text}")
        self.s["order"].append(fid)
        self.event(f"{fid}: added by you: {title}")
        return self.organise(d["to"] if d.get("to") in ("start", "queue", "backlog") else "queue", f, {})

    # ---- what the page can do ----
    def action(self, d):
        kind, f = d.get("action"), self.s["features"].get(d.get("feature"))
        text = str(d.get("text") or "").strip()
        with self.lock:
            if kind == "pause":
                self.pause("you pressed Pause", mine=True)
            elif kind == "resume":
                was, self.s["paused"] = self.s["paused"], None
                if d.get("force"):
                    self.s["limit"].update(ignore_until=self.s["limit"].get("until", 0), until=0)
                self.event("Building started by you" if was == IDLE else "Resumed")
            elif kind in ("stop", "quit"):
                self.relaunch = kind == "stop"  # stopped: the agents end but the menu stays. quit: everything closes
                self.event("Building stopped by you" if kind == "stop" else "Midas closed by you")
                threading.Thread(target=self.shutdown, daemon=True).start()
            elif kind == "answer" and text:
                q = next(x for x in self.s["questions"] if x["id"] == d["id"])
                qf, was = self.s["features"].get(q["feature"]), q["state"]
                q["answer"], q["state"] = text, "answered"
                if was == "parked" and qf and qf["status"] == "waiting" and not self.open_questions(qf):
                    qf["status"], qf["queued"] = "ready", True
                    self.s["order"].remove(qf["id"])
                    self.s["order"].insert(0, qf["id"])
                elif was in ("auto", "answered") and qf:
                    self.revise(qf, f"Changed decision. Question: {q['question']} New answer: {text}")
                self.event(f"{q['feature']}: you answered a question")
            elif kind == "message" and f and text:
                now_ = self.send((f["id"], d["agent"]), "Message from the user: " + text)
                if not now_:
                    if f["status"] not in ("building", "ready", "paused", "waiting"):
                        return "This task is finished, so its agents are gone. Use 'Request a change' on its page instead."
                    f["mail"].setdefault(d["agent"], []).append(text)
                self.log((f["id"], d["agent"]), "You: " + text + ("" if now_ else " (it reads this when it next starts)"))
            elif kind in ("ok", "change") and f:
                if kind == "change" and not text:
                    return "Say what should change."
                if why := self.answer_gate(f, kind == "ok", text):
                    return why
                if d.get("resume") and self.s["paused"]:
                    self.s["paused"] = None
                    self.event("Building started by you")
            elif kind == "explain" and f:
                if not text:
                    return "Type your question."
                if why := self.explain(f, str(d.get("agent") or "reader"), text):
                    return why
            elif kind == "unask" and f:
                if p := self.asking.get(f["id"]):
                    f["asks"][-1]["error"] = "You cancelled this question."
                    threading.Thread(target=envs.kill, args=(p,), daemon=True).start()
            elif kind == "seen" and f:
                for x in f["asks"]:
                    x["seen"] = x["seen"] or x["state"] != "working"
            elif kind == "commit" and f:
                why = self.commit(f, d.get("repos") or {})
                self.save()
                self.report()
                return why
            elif kind == "undo" and f:
                if why := self.undo(f, d.get("repo"), d.get("sha")):
                    return why
            elif kind == "push" and f:
                if why := self.push(f, d.get("shas") or {}):
                    return why
            elif kind == "draft" and f:
                if why := self.draft(f, d.get("repos") or {}):
                    return why
            elif kind == "alerts":
                self.s["alerts"] = bool(d.get("on"))
            elif kind == "revise" and f and text:
                self.revise(f, text)
            elif kind == "next" and f:
                return self.organise("queue", f, {"after": ""}) or self.save()
            elif kind in ("start", "queue", "backlog", "hold", "delete", "restore", "approve", "reopen", "merged", "stops", "input", "uninput", "redo", "mark", "unmark"):
                fs = [self.s["features"][i] for i in d.get("features") or [d.get("feature")] if i in self.s["features"]]
                why = [w for f in fs if (w := self.organise(kind, f, d))]
                self.save()
                self.report()
                return " ".join(why) or None
            elif kind == "add":
                if why := self.add(d):
                    return why
            elif kind == "auto":
                self.s["auto"] = bool(d.get("on"))
            elif kind == "skip" and f:
                if f["status"] == "building":
                    self.halt(f, "skip")
                elif f["status"] in ("ready", "waiting"):
                    f["status"] = "skipped"
            elif kind in ("services", "upgrade", "switch"):
                return self.manage(kind, d, f)
            elif kind == "open":
                return self.open(d.get("what"), f)
            elif kind == "try" and f and f["env"]:
                threading.Thread(target=self.try_build, args=(f,), daemon=True).start()
            elif kind == "untry":
                if self.try_stack:
                    self.try_stack.stop()
                    self.try_stack = None
            else:
                return "That is not possible right now."
            self.save()
        self.report()
        return None

    # ---- the user's own services ----
    def running(self):
        """The task the user's services run (or None for their own checkouts), and the task opened with Try it."""
        return self.active(), self.s["features"].get(getattr(self.try_stack, "feature", None))

    def active(self):
        """The feature the user's services run from, or None for the user's checkouts."""
        f = self.s["features"].get(self.s.get("active"))
        return f if f and f["env"] else None

    def manage(self, kind, d, f):
        """Start, stop, migrate or switch in the background; the page shows progress. Returns the reason if it cannot."""
        if self.dev["busy"]:
            return f"Wait a moment: {self.dev['busy'].lower()}."
        cur = self.active()
        if kind == "services":
            act, target = d.get("do"), d.get("target") or "all"
            which = {"all": ["celery", "api", "web"], "backend": ["api", "celery"]}.get(target) or [target]
            if act not in ("start", "stop", "restart") or not set(which) <= set(services.NAMES):
                return "That is not possible."
            what = {"all": "all services", "backend": "the backend"}.get(target) or services.NAMES[target]
            doing, done = {"start": ("Starting", "started"), "stop": ("Stopping", "stopped"), "restart": ("Restarting", "restarted")}[act]
            job, busy, ok = (lambda: services.control(cur, act, which)), f"{doing} {what}", f"{what[0].upper() + what[1:]} {done} by you"
        elif kind == "upgrade":
            job, busy, ok = (lambda: services.upgrade(cur)), "Upgrading the database to the Alembic head", "Database upgraded to the Alembic head by you"
        else:
            if d.get("feature") and not (f and f["env"]):
                return "This task has no branch yet."
            if f and f["status"] == "building":
                return "Agents are changing this branch right now. Pause the task first."
            if f and not services.runnable(f):
                return "This branch's copied dependencies were removed after it was merged, so it can no longer be run from here."
            if f is cur:
                return "You are already on it."
            name = f["env"]["branch"] if f else "your own checkout"
            job, busy, ok = (lambda: self.switch(cur, f)), f"Switching to {name}", f"Switched to {name} by you"

        def go():
            try:
                good, text = job()
            except Exception as e:
                good, text = False, f"{type(e).__name__}: {e}"
            with self.lock:
                self.dev = {"busy": None, "last": {"ok": good, "what": ok.removesuffix(" by you") if good else busy + " did not work", "text": text[-6000:], "at": time.time()}}
                self.event(ok if good else f"Could not finish: {busy[0].lower() + busy[1:]}. See Services")
        self.dev["busy"] = busy
        threading.Thread(target=go, daemon=True).start()

    def switch(self, old, new):
        """Run the user's services from another branch's folder. No checkout is touched; what was running is started again."""
        was = [s for s in services.NAMES if services.alive(old, s)]
        good, text = services.control(old, "stop", was)
        if not good:
            return False, text + "\nSome services did not stop, so nothing was switched."
        self.s["active"] = new["id"] if new else None
        self.save()
        if not was:
            return True, text + "\nNo services were running. Start them when you need them."
        good, more = services.control(new, "start", was)
        return good, text + "\n" + more

    def open(self, what, f):
        f = f if f and f["env"] else self.active()
        folder = str(services.root(f))
        cmd = {"editor": ["code", folder], "terminal": ["gnome-terminal", f"--working-directory={folder}"],
               "app": ["xdg-open", f"http://localhost:{services.PORTS['web']}"], "try": ["xdg-open", f"http://localhost:{envs.SLOTS['try'][1]}"]}.get(what)
        if not cmd or not shutil.which(cmd[0]):
            return f"{cmd[0] if cmd else what} is not available on this computer."
        subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)

    def open_questions(self, f):
        return [q for q in self.s["questions"] if q["feature"] == f["id"] and q["state"] in ("open", "parked")]

    def revise(self, f, text):
        """Feedback on a feature: finished ones get another round, running ones hear it straight away."""
        if f["status"] == "building":
            sent = [k for k in list(self.live) if k[0] == f["id"] and not k[1].startswith("tester") and self.send(k, "Message from the user: " + text)]
            if sent:
                return
        if f["status"] in ("ready", "paused") and f["round"] and f"plan-{f['round']}" not in f["steps"]:
            f["feedback"][-1] += "\n" + text  # the change round it joins has not been planned yet
        elif f["gate"] and not f["gate"]["answer"]:
            self.answer_gate(f, False, text)
        elif f["status"] in ("built", "failed", "building", "paused", "ready", "approved") and "spec" in f["steps"]:
            f["feedback"].append(text)
            f["next_round"] = True  # a running or paused feature takes this up once it is built
            if f["status"] in ("built", "failed", "approved"):
                self.start_round(f)
        else:
            f["note"] = (f["note"] + "\nUser: " + text).strip()

    def start_round(self, f):
        f["round"], f["next_round"], f["status"], f["pending"], f["queued"], f["gate"] = f["round"] + 1, False, "ready", {}, True, None
        f["from"] = {"step": "plan", "at": time.time()}
        self.adopt(f)
        self.s["order"].remove(f["id"])
        self.s["order"].insert(0, f["id"])

    def adopt(self, f):
        """Before agents touch the task again: whatever is committed by now is where they start."""
        f["git"]["error"] = {}
        try:
            if f["env"]:
                envs.adopt(f["env"])
        except (envs.EnvError, OSError) as e:
            print(f"{f['id']}: {e}", flush=True)

    def try_build(self, f):
        try:
            if self.try_stack:
                self.try_stack.stop()
            self.event(f"{f['id']}: starting it for you")
            self.try_stack = envs.Stack(f["env"], "try").start()
            self.try_stack.feature = f["id"]
            self.event(f"{f['id']}: open http://localhost:{self.try_stack.web}")
        except Exception as e:
            self.try_stack = None
            self.event(f"{f['id']}: could not start ({str(e)[:200]})")

    def shutdown(self):
        with self.lock:
            if self.stopping:
                return
            self.stopping = True
            self.wake.notify_all()
            procs = [*self.procs.values(), *(p for p in self.asking.values() if p)]
        for p in procs + list(envs.RUNNING):
            envs.kill(p)
        for s in (self.stack, self.try_stack):
            if s:
                s.stop()

    def view(self):
        cur = self.active()
        dev = {**self.dev, "services": services.status(cur), "branches": services.branches(cur), "active": cur["id"] if cur else None, "folder": str(services.root(cur))}
        with self.lock:
            fs = []
            for i in self.s["order"]:
                f = self.s["features"][i]
                fs.append({k: f[k] for k in ("id", "title", "tier", "status", "stage", "note", "round", "result", "work", "queued", "since", "stops", "skips")} | {"git": {k: f["git"][k] for k in ("busy", "sum")} | {"failed": bool(f["git"]["error"])},
                    "text": re.sub(r"^\*\*.+?\*\*[\s:.]*", "", f["line"]), "stopping": bool(f.get("skip")), "gate": f["gate"] and f["gate"]["step"], "tokens": self.usage.totals.get(i, {}).get("tokens", 0), "runnable": bool(f["env"]) and services.runnable(f),
                    "branch": (f["env"] or {}).get("branch"), "ws": (f["env"] or {}).get("ws"), "waits": self.unmet(f) if f["status"] == "ready" else [],
                    "cost": round(sum(a["cost"] for a in f["agents"].values()) + f["app_spend"] + f["spent"], 2)})
            cur = next((f for f in self.s["features"].values() if f["status"] == "building"), None) or (self.s["triage"] if "triage" in self.s and not self.s["triage"]["steps"] else None)
            agents = panel.agents(cur, self.s, self.logs) if cur else []
            cap = CFG["max_features_per_run"]
            capped = bool(cap and self.built_now + bool(cur and not cur.get("queued")) >= cap)
            v = {"dev": dev, "idle": self.s["paused"] == IDLE, "cap": cap if capped else None, "auto": self.s.get("auto", True), "tiers": CFG["tiers"], "phase": self.phase, "paused": self.s["paused"], "limit": self.s["limit"], "features": fs, "agents": agents, "now": time.time(),
                    "v": 7, "days": self.usage.days(), "needs": panel.needs(self.s), "alerts": self.s.get("alerts", True), "current": panel.progress(cur) if cur and cur["id"] != "QUEUE" else None,
                    "events": self.s["events"][-200:], "try": getattr(self.try_stack, "feature", None), "try_port": envs.SLOTS["try"][1]}
            return v

    def task(self, fid):
        """Everything the task screen shows."""
        with self.lock:
            f = self.s["features"][fid]
            out = panel.detail(f, self.s, self.logs, [x for x in self.usage.runs if x["task"] == fid])
        why, can = self.markable(f)
        out["mark"] = {"why": why, "can": can}
        for x in out["steps"]:
            if m := f["marked"].get(f"{f['round']}-{x['id']}"):
                x.update(by="you", said=m["text"], undo=self.unmarkable(f, x["id"]))
        out["git"] = {"repos": self.look(f), "why": self.busy_git(f), "whyPush": self.busy_git(f, push=True), "busy": f["git"]["busy"], "error": f["git"]["error"].get("push", "")} if f["env"] and Path(f["env"]["ws"]).exists() and f["status"] not in ("building", "ready", "merged", "deleted") else None
        return out

    def usage_view(self):
        with self.lock:
            program = panel.program_runs(self.s)
        return {"runs": self.usage.runs + program, "tips": self.usage.tips, "steps": usage.STEP | panel.PROGRAM, "home": str(HERE)}

    def watch_usage(self):
        looked = 0
        while not self.stopping:
            if time.time() > looked + 60:  # the user may also commit in an editor or a terminal
                looked = time.time()
                for f in list(self.s["features"].values()):
                    if f["env"] and f["status"] in ("built", "approved") and not f["git"]["busy"] and Path(f["env"]["ws"]).exists():
                        self.look(f)
            try:
                with self.lock:
                    tasks = {k: {"work": f["work"], "steps": list(f["steps"])} for k, f in [*self.s["features"].items(), ("QUEUE", self.s.get("triage") or {"work": None, "steps": []})] if f["work"]}
                self.usage.refresh(tasks)
            except Exception as e:  # only the counters suffer
                print(f"usage: {type(e).__name__}: {e}", flush=True)
            time.sleep(3)

    def report(self):
        with self.lock:
            fs, qs = [self.s["features"][i] for i in self.s["order"]], self.s["questions"]
            o = [f"# Midas report", "", f"Updated {now()}. Costs are Claude's own estimates at API prices.", "", "## Waiting for your answer", ""]
            o += [f"- **{q['feature']}**: {q['question']} Recommended: {q['recommended'] or 'none'}. {'The feature is set aside until you answer.' if q['state'] == 'parked' else ''}" for q in qs if q["state"] in ("open", "parked") and self.s["features"].get(q["feature"], {}).get("status") != "deleted"] or ["Nothing."]
            o += [f"- **{f['id']} {f['title']}**: the {f['gate']['step']} waits for your OK." for f in fs if f["gate"] and not f["gate"]["answer"] and f["status"] != "deleted"]
            o += ["", "## Decided without you (no reply in time)", ""]
            o += [f"- **{q['feature']}**: {q['question']} Went with: {q['answer']}" for q in qs if q["state"] == "auto"] or ["Nothing."]
            o += ["", "## Built, ready for review", ""]
            for f in fs:
                if f["status"] in ("built", "merged", "approved") and f["result"]:
                    t, c = f["result"]["test"], f["result"]["checks"]
                    test_cost = sum(a["cost"] for n, a in f["agents"].items() if n.startswith("tester")) + f["app_spend"] + f["test_spent"]
                    cost = sum(a["cost"] for a in f["agents"].values()) + f["app_spend"] + f["spent"]
                    o += [f"### {f['id']} {f['title']}{'' if f['status'] == 'built' else ' (' + f['status'] + ')'}", "",
                          f"- Branch `{f['env']['branch']}` in `{f['env']['ws']}`, {stands(f)}, {sum(map(len, f['result']['files'].values()))} files changed",
                          f"- Checks: {'done by you' if 'checks' in f['result'].get('by', []) else 'skipped' if f['result'].get('unchecked') else 'no new failures' if not c else 'NEW FAILURES in ' + ', '.join(c)}",
                          "- Test: done by you" if "test" in f["result"].get("by", []) else f"- Test cases: {t.get('passed', 0)} passed, {t.get('failed', 0)} failed, {t.get('manual', 0)} for you to run{'. NOT FINISHED: ' + str(t['incomplete']) if t.get('incomplete') else ''}",
                          f"- Cost: ${cost:.2f}, of which testing ${test_cost:.2f}", f"- Documents: `{f['work']}` (start with test_cases.md)"]
                    o += ["- Choices the agents made:"] + [f"  - {d}" for d in f["decisions"]] if f["decisions"] else []
                    o.append("")
            o += ["## Not built", ""]
            o += [f"- **{f['id']} {f['title']}**: {f['status'].replace('_', ' ')}. {f['note']}" for f in fs if f["status"] in ("failed", "paused", "skipped", "waiting", "in_progress", "already_done")] or ["Nothing."]
            o += [f"- **{f['id']} {f['title']}**: waits for {', '.join(self.unmet(f))} to be merged" for f in fs if f["status"] == "ready" and self.unmet(f)]
            REPORT.write_text("\n".join(o) + "\n")


def serve(runner):
    port = CFG["ui_port"]

    class H(BaseHTTPRequestHandler):
        def log_message(self, *a): pass

        def reply(self, code, body, kind="application/json"):
            body = body.encode()
            self.send_response(code)
            for k, v in (("Content-Type", kind + "; charset=utf-8"), ("Content-Length", str(len(body))), ("Cache-Control", "no-store"),
                         ("Referrer-Policy", "no-referrer"), ("X-Frame-Options", "DENY")):
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(body)

        def allowed(self):
            # This page can instruct agents that run commands, so other sites must not reach it.
            host_ok = self.headers.get("Host") in (f"127.0.0.1:{port}", f"localhost:{port}")
            return host_ok and secrets.compare_digest(self.headers.get("X-Token") or "", runner.token)

        def do_GET(self):
            if self.path.split("?")[0] == "/":
                return self.reply(200, (HERE / "ui.html").read_text(), "text/html")  # read each time, so page edits show on reload
            if self.path == "/state" and self.allowed():
                return self.reply(200, json.dumps(runner.view()))
            if self.path == "/accounts" and self.allowed():
                return self.reply(200, json.dumps(accounts.view(*runner.running())))
            if self.path == "/usage" and self.allowed():
                return self.reply(200, json.dumps(runner.usage_view()))
            if (m := re.fullmatch(r"/task/([A-Z0-9-]+)", self.path)) and m[1] in runner.s["features"] and self.allowed():
                return self.reply(200, json.dumps(runner.task(m[1])))
            if (m := re.fullmatch(r"/doc/([A-Z0-9-]+)/([\w./-]+)", self.path)) and m[1] in runner.s["features"] and self.allowed():
                return self.reply(200, json.dumps({"text": panel.document(runner.s["features"][m[1]], m[2])}))
            if (m := re.fullmatch(r"/changes/([A-Z0-9-]+)", self.path)) and m[1] in runner.s["features"] and self.allowed():
                return self.reply(200, json.dumps(runner.changes(m[1])))
            if (m := re.fullmatch(r"/draft/([A-Z0-9-]+)", self.path)) and m[1] in runner.s["features"] and self.allowed():
                return self.reply(200, json.dumps(runner.s["features"][m[1]]["git"]["draft"]))
            if (m := re.fullmatch(r"/commit/([A-Z0-9-]+)/(mimir-\w+)/([0-9a-f]{40})", self.path)) and m[1] in runner.s["features"] and m[2] in envs.REPOS and self.allowed():
                try:
                    return self.reply(200, json.dumps(saving.shown(runner.s["features"][m[1]]["env"], m[2], m[3])))
                except (envs.EnvError, OSError, TypeError, subprocess.TimeoutExpired) as e:
                    return self.reply(200, json.dumps({"error": f"{e}"[-300:]}))
            if (m := re.fullmatch(r"/log/(\w+)", self.path)) and m[1] in services.NAMES and self.allowed():
                return self.reply(200, json.dumps({"text": services.log(runner.active(), m[1])}))
            self.reply(403, '{"error":"Open the link printed in the terminal."}')

        def do_POST(self):
            if not self.allowed():
                return self.reply(403, "{}")
            try:
                d = json.loads(self.rfile.read(min(int(self.headers.get("Content-Length") or 0), 1_000_000)))
                if d.get("action") == "signin":
                    return self.reply(200, json.dumps({"error": accounts.sign_in(*runner.running(), d.get("where"), d.get("email"))}))
                self.reply(200, json.dumps({"error": runner.action(d)}))
            except Exception as e:
                self.reply(400, json.dumps({"error": f"{type(e).__name__}: {e}"}))

    srv = ThreadingHTTPServer(("127.0.0.1", port), H)
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    threading.Thread(target=runner.watch_usage, daemon=True).start()
    return f"http://localhost:{port}/#{runner.token}"


def main():
    lockf = open(envs.DATA / ".lock", "w")  # one Midas per task list
    try:
        fcntl.flock(lockf, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        sys.exit("Midas is already running.")
    r = Runner("--idle" in sys.argv)
    url = serve(r)
    with open(os.open(URL_FILE, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as fh:  # lets Midas find this program
        fh.write(url)
    r.event("Program opened, building not started" if r.s["paused"] else "Program started")
    print(f"\n  Midas\n  Open {url}\n  Ctrl+C stops it; starting it again continues where it left off.\n", flush=True)
    if "--no-open" not in sys.argv and shutil.which("xdg-open"):
        subprocess.Popen(["xdg-open", url], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    t = threading.Thread(target=r.loop, daemon=True)
    t.start()
    def leave(*_):
        r.relaunch = False
        raise KeyboardInterrupt("the terminal or login session was closed")
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, leave)
    try:
        while t.is_alive():
            t.join(1)
        while r.s["paused"] and not r.stopping:  # crashed: keep the page up so the reason is visible
            time.sleep(1)
    except KeyboardInterrupt as e:
        r.relaunch = False
        r.event(f"Stopped: {e}" if str(e) else "Stopped by you in the terminal")
    r.shutdown()
    t.join(30)
    r.save()
    r.report()
    if r.relaunch:
        os.environ["AUTOBUILD_TOKEN"] = r.token
        sys.stdout.flush()
        os.execv(sys.executable, [sys.executable, str(HERE / "run.py"), "--idle", "--no-open"])
    if URL_FILE.exists() and URL_FILE.read_text() == url:
        URL_FILE.unlink()


if __name__ == "__main__":
    main()
