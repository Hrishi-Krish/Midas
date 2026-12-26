"""Where the agents' tokens, time and commands went. Read from the logs they leave behind, so finished tasks count too.
Claude reports running totals per session, so each run is the difference from the run before it in the same session."""
import json, re, statistics
from collections import Counter, defaultdict
from datetime import date, datetime, timedelta
from pathlib import Path

STEP = {"triage": "Order the queue", "spec": "Brainstorm", "respec": "Redo the brainstorm", "plan": "Plan", "replan": "Redo the plan", "decide": "Settle builders' questions",
        "build": "Build", "fix": "Fix problems", "test": "Test", "retest": "Test again", "explain": "Explain to you", "draft": "Draft commit messages"}
BACK = {"respec", "replan", "decide", "fix", "retest"}  # work that went backwards
ROLE = {"triage": "Queue planner", "brainstorm": "Brainstormer", "planner": "Planner", "tester": "Tester", "BE": "Backend builder", "FE": "Frontend builder", "explain": "Explainer", "draft": "Commit drafter"}
KINDS = ("fresh", "write", "read", "out")
FILE = re.compile(r"[\w@./-]+\.(?:py|tsx?|jsx?|md|css|html|json|sql|ya?ml|toml)\b")
# Commands that are meant to be run again after a change, so repeating them is not waste.
AGAIN = re.compile(r"pytest|vitest|eslint|\btsc\b|ruff|alembic|\bnpm\b|\bnode\b|curl|git (diff|status)|psql|sleep|python|\bls\b|tail")


def role(agent):
    return ROLE.get(agent.split("-")[0], agent)


def step_of(key):
    k, *rest = key.split("-")
    if k == "spec" and rest:
        return "respec"
    if k == "plan" and len(rest) > 1:
        return "replan"
    return "retest" if k == "test" and rest[-1:] != ["0"] else k


def stamp(d):
    try:
        return datetime.fromisoformat(d["written_at"].replace("Z", "+00:00")).timestamp()
    except (KeyError, ValueError):
        return None


class Log:
    """One agent's log file. Only what was added since the last look is read."""

    def __init__(self, path):
        self.path, self.pos, self.runs, self.cur, self.key, self.base = path, 0, [], None, None, None
        self.steps = ()  # finished steps of the task, to tell a fix from an answered question
        self.totals = {}  # session: totals so far, as Claude reported them

    def update(self):
        size = self.path.stat().st_size
        if size == self.pos:
            return False
        if size < self.pos:
            steps = self.steps
            self.__init__(self.path)
            self.steps = steps
        with open(self.path, "rb") as fh:
            fh.seek(self.pos)
            data = fh.read()
        end = data.rfind(b"\n") + 1  # the last line may still be being written
        self.pos += end
        for line in data[:end].splitlines():
            try:
                self.line(json.loads(line))
            except (ValueError, KeyError, TypeError, AttributeError):
                pass
        return end > 0

    def guess(self):
        """The step of a run made before the program wrote it down: an agent's later runs are follow-ups."""
        kind = {"brainstorm": "spec", "planner": "plan", "tester": "test", "triage": "triage"}.get(self.path.stem.split("-")[0], "build")
        done = [r for r in self.runs if r["ok"]]
        if self.runs and not self.runs[-1]["ok"]:
            return self.runs[-1]["step"]  # cut off, then carried on
        later = {"plan": "decide", "build": "fix" if any(k.startswith("fix") for k in self.steps) else "build", "test": "retest"}
        return later.get(kind, kind) if done else kind

    def line(self, d):
        t = d.get("type")
        if t == "autobuild":
            self.key, self.base = d["step"], d.get("base")
            return
        if t == "system" and d.get("subtype") == "init":
            self.cur = {"agent": self.path.stem, "role": role(self.path.stem), "step": step_of(self.key) if self.key else self.guess(), "session": d["session_id"],
                        "model": d.get("model") or "", "at": None, "end": None, "ms": 0, "wait": 0, "tok": dict.fromkeys(KINDS, 0), "cost": 0, "part": True, "ok": False,
                        "cmds": 0, "tools": 0, "helpers": 0, "fails": 0, "blocked": 0, "repeats": 0, "files": Counter(), "seen": set(), "ids": {}, "why": Counter()}
            self.runs.append(self.cur)
            if self.base and d["session_id"] not in self.totals:  # a copy of a conversation starts with the totals of the original
                self.totals[d["session_id"]] = self.base
            self.key = None
            return
        r = self.cur
        if r is None:
            return
        if at := stamp(d):
            r["at"], r["end"] = r["at"] or at, at
        if t == "assistant":
            m = d["message"]
            u = m.get("usage") or {}
            r["ids"][m.get("id")] = {"fresh": u.get("input_tokens") or 0, "write": u.get("cache_creation_input_tokens") or 0, "read": u.get("cache_read_input_tokens") or 0, "out": u.get("output_tokens") or 0}
            for c in m.get("content", []):
                if c.get("type") == "tool_use":
                    self.tool(r, c["name"], c.get("input") or {})
        elif t == "user" and isinstance(d["message"].get("content"), list):
            for c in d["message"]["content"]:
                if c.get("type") == "tool_result" and c.get("is_error"):
                    text = c["content"] if isinstance(c["content"], str) else " ".join(x.get("text", "") for x in c["content"] or [])
                    blocked = "Blocked by autobuild" in text
                    r["blocked" if blocked else "fails"] += 1
        elif t == "result":
            old = self.totals.get(r["session"], {})
            new = {"cost": d.get("total_cost_usd") or 0, "api": d.get("duration_api_ms") or 0, "helpers": (d.get("subagent_stats") or {}).get("spawned") or 0}
            for k, name in zip(KINDS, ("inputTokens", "cacheCreationInputTokens", "cacheReadInputTokens", "outputTokens")):
                new[k] = sum(m.get(name) or 0 for m in (d.get("modelUsage") or {}).values())
            if not any(new[k] for k in KINDS):  # some failures come without totals
                new = {**old, "cost": max(new["cost"], old.get("cost", 0))} if old else new
            if new["cost"] < old.get("cost", 0) - 1e-6:
                old = {}  # the session was counted afresh
            got = {k: max(0, new.get(k, 0) - old.get(k, 0)) for k in new}
            cut = [x for x in self.runs if x["session"] == r["session"] and x["part"] and x is not r]
            for x in cut:  # a run that was cut off is inside this total; what it is known to have used stays with it
                est = self.known(x)
                for k in KINDS:
                    got[k] = max(0, got[k] - est[k])
            r.update(tok={k: got.get(k, 0) for k in KINDS}, cost=got["cost"], ms=d.get("duration_ms") or 0, part=False, ok=not d.get("is_error"))
            r["wait"] = max(0, r["ms"] - got.get("api", 0)) if got.get("api") else 0
            r["helpers"] = max(r["helpers"], got.get("helpers", 0))
            for x in cut:
                x["part"], x["known"] = False, True
            self.totals[r["session"]] = new
            self.cur = None

    @staticmethod
    def known(r):
        return {k: sum(u[k] for u in r["ids"].values()) for k in KINDS}

    @staticmethod
    def tool(r, name, i):
        r["tools"] += 1
        if name in ("Agent", "Task"):
            r["helpers"] += 1
        text = str(i.get("command") or i.get("file_path") or "")
        if name == "Bash":
            r["cmds"] += 1
        if name in ("Bash", "Read"):
            full = name + text + str(i.get("offset", ""))
            if full in r["seen"] and not AGAIN.search(text):
                r["repeats"] += 1
            r["seen"].add(full)
            if name == "Read" or re.search(r"\b(cat|sed -n|head|grep|rg|less|awk)\b", text):
                for p in {re.sub(r"^.*?(?:mimir-(?:backend|frontend)/|/work/[^/]+/)", "", p) for p in FILE.findall(text)}:
                    if not p.startswith(("/", ".")) and "/" in p or p in ("plan.md", "brief.md", "decisions.md"):
                        r["files"][p] += 1

    def rows(self, task):
        out = []
        for r in self.runs:
            tok = r["tok"] if any(r["tok"].values()) else self.known(r)
            ms = r["ms"] or int(1000 * ((r["end"] or 0) - (r["at"] or 0)))
            out.append({"task": task, **{k: r[k] for k in ("agent", "role", "step", "model", "at", "wait", "cost", "ok", "cmds", "tools", "helpers", "fails", "blocked", "repeats")},
                        "ms": ms, "tok": tok, "tokens": sum(tok.values()), "procs": 1 + r["helpers"], "memory": max((sum(u[k] for k in ("fresh", "write", "read")) for u in r["ids"].values()), default=0) if r["ids"] else 0, "part": not r["ok"] and not r["ms"], "live": r is self.cur, "back": r["step"] in BACK})
        return out


class Usage:
    def __init__(self):
        self.logs, self.runs, self.totals, self.tips = {}, [], {}, []

    def session(self, fid, session):
        """The totals of one conversation so far."""
        return next((dict(log.totals[session]) for (i, _), log in list(self.logs.items()) if i == fid and session in log.totals), None)

    def days(self, n=7):
        """Cost and tokens of the last n days, today last."""
        today, out = date.today(), []
        for i in range(n - 1, -1, -1):
            d = today - timedelta(days=i)
            xs = [x for x in self.runs if x["at"] and date.fromtimestamp(x["at"]) == d]
            out.append({"day": d.isoformat(), "cost": round(sum(x["cost"] for x in xs), 2), "tokens": sum(x["tokens"] for x in xs)})
        return out

    def refresh(self, tasks):
        """tasks: {id: feature}. Reads what is new and swaps in fresh results; safe to call from its own thread."""
        changed = False
        for fid, f in tasks.items():
            for p in sorted((Path(f["work"]) / "logs").glob("*.jsonl")) if f.get("work") else []:
                log = self.logs.get((fid, p)) or self.logs.setdefault((fid, p), Log(p))
                log.steps = f.get("steps") or ()
                try:
                    changed |= log.update()
                except OSError:
                    pass
        if not changed and self.runs:
            return
        runs = [x for (fid, _), log in list(self.logs.items()) for x in log.rows(fid)]
        totals = defaultdict(lambda: {"tokens": 0, "cost": 0, "ms": 0, **dict.fromkeys(KINDS, 0)})
        for x in runs:
            t = totals[x["task"]]
            for k in ("tokens", "cost", "ms"):
                t[k] += x[k]
            for k in KINDS:
                t[k] += x["tok"][k]
        self.runs, self.totals = runs, dict(totals)
        self.tips = findings([x for x in runs if x["step"] not in ("explain", "draft")], {k: log for k, log in self.logs.items() if not k[1].stem.startswith(("explain", "draft"))})


def big(n):
    return f"{n / 1e6:.1f}M" if n >= 1e6 else f"{n / 1e3:.0f}k" if n >= 1e3 else str(int(n))


def mins(ms):
    return f"{ms / 60000:.0f} min" if ms >= 60000 else f"{ms / 1000:.0f} s"


def findings(runs, logs):
    """Plain sentences on what looks inefficient, redundant or backwards, worst first. No AI: only counting."""
    out, total = [], sum(x["cost"] for x in runs) or 1

    def add(kind, title, detail, tip, cost, **where):
        out.append({"kind": kind, "title": title, "detail": detail, "tip": tip, "weight": round(cost, 3), **where})

    back = [x for x in runs if x["back"]]
    if back:
        by = Counter()
        for x in back:
            by[x["step"]] += x["cost"]
        cost, tasks = sum(by.values()), {x["task"] for x in back}
        add("backwards", f"{100 * cost / total:.0f}% of the cost went on going back over finished work",
            "; ".join(f"{STEP[k].lower()}: ${v:.2f}" for k, v in by.most_common()) + f". Tasks: {', '.join(sorted(tasks))}.",
            "Read the plan of the task that went back most. What the builders had to ask, or got wrong, is usually missing there; adding it to prompts/plan.md stops it coming back.", cost)
    groups = defaultdict(lambda: defaultdict(list))
    for x in runs:
        groups[x["role"]][x["task"]].append(x)
    dear = defaultdict(list)
    for name, tasks in groups.items():
        cost = {t: sum(x["cost"] for x in xs) for t, xs in tasks.items()}
        if len(cost) >= 3:
            usual = statistics.median(cost.values())
            for t, c in cost.items():
                if usual and c > 1.8 * usual and c - usual > 0.5:
                    dear[t].append((c - usual, f"{name.lower()} ${c:.2f}, usually ${usual:.2f}", name))
        flat = [x for xs in tasks.values() for x in xs]
        cmds, fails = sum(x["tools"] for x in flat), sum(x["fails"] for x in flat)
        if cmds >= 20 and fails / cmds > 0.06:
            worst = max(tasks, key=lambda t: sum(x["fails"] for x in tasks[t]))
            add("inefficient", f"{100 * fails / cmds:.0f}% of the {name.lower()}'s commands failed", f"{fails} of {cmds}, most of them on {worst}.",
                "Open that agent's activity to see which command it kept getting wrong, then put the right one in prompts/rules.md.", total * 0.01 * fails / 10, role=name, task=worst)
    for t, xs in dear.items():
        xs.sort(reverse=True)
        extra = sum(x[0] for x in xs)
        add("inefficient", f"{t} cost ${extra:.2f} more than tasks usually do", "; ".join(x[1] for x in xs) + ".",
            "Usually the task was too big for one go. When its brainstorm comes for approval, ask for a smaller version or split it into two tasks.", extra, task=t, roles=[x[2] for x in xs])
    for x in runs:
        if x["wait"] > 6 * 60000 and x["wait"] > 0.6 * x["ms"]:
            add("inefficient", f"The {x['role'].lower()} spent {mins(x['wait'])} waiting for its own commands on {x['task']}", f"{mins(x['ms'])} in all, for {x['cmds']} commands.",
                "It probably ran a whole test suite, which the program runs afterwards anyway. Tell it which tests to run with an input before the build step.", 0.2, task=x["task"], role=x["role"])
    seen, again = defaultdict(lambda: defaultdict(set)), defaultdict(list)
    for (task, _), log in logs.items():
        n, times = Counter(), sum(r["repeats"] for r in log.runs)
        for r in log.runs:
            n.update(r["files"])
            for p in r["files"]:
                seen[task][p].add(role(r["agent"]))
        often = [(p, c) for p, c in n.most_common(4) if c >= 5]
        if often or times >= 3:
            again[role(log.path.stem)].append((sum(c for _, c in often) + times, task, often, times))
    for who, xs in again.items():
        xs.sort(key=lambda x: -x[0])
        _, task, often, times = xs[0]
        n = len({x[1] for x in xs})
        add("redundant", f"The {who.lower()} opened the same files again and again on {n} task{'s' if n > 1 else ''}",
            f"Most on {task}: " + "; ".join([f"{p} {c} times" for p, c in often[:3]] + ([f"{times} commands were exact repeats"] if times else [])) + ".",
            "Large files read in pieces cost tokens each time. Naming the exact functions in the plan avoids it.", 0.02 * sum(x[0] for x in xs), task=task, role=who)
    for task, files in seen.items():
        shared = [p for p, who in files.items() if len(who) >= 4 and not p.endswith(".md")]
        if len(shared) >= 3:
            add("redundant", f"{len(shared)} code files were read by four or more agents on {task}", ", ".join(shared[:4]) + ("…" if len(shared) > 4 else "") + ".",
                "Every agent starts without what the others read. The plan can quote the few lines that matter, so builders and tester need not open them.", 0.03 * len(shared), task=task)
    blocked = Counter()
    for x in runs:
        blocked[x["role"]] += x["blocked"]
    for name, n in blocked.items():
        if n >= 2:
            add("inefficient", f"The {name.lower()} tried {n} things that are not allowed", "The program blocked them, so nothing happened, but each try cost a turn.",
                "Say the rule more plainly in prompts/rules.md.", 0.02 * n, role=name)
    cut = [x for x in runs if not x["ok"] and not x["live"]]
    if cut:
        add("backwards", f"{len(cut)} agent run{'s were' if len(cut) > 1 else ' was'} cut off before finishing", ", ".join(sorted({f"{x['role'].lower()} on {x['task']}" for x in cut})) + ".",
            "Stop building ends agents mid-sentence. Pause building lets them finish their turn first, so nothing is done twice.", sum(x["cost"] for x in cut) + 0.05)
    return sorted(out, key=lambda x: -x["weight"])[:14]
