"""Loop tests with a scripted stand-in for Claude and a stubbed environment. No AI cost.
Run: python3 -m unittest discover -s tests"""
import json, os, sys, tempfile, threading, time, unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import envs, run

class FakeStack:
    web, api = 1, 2
    def __init__(self, *a): pass
    def start(self): return self
    def stop(self): pass

class Loop(unittest.TestCase):
    def setUp(self):
        self.d = Path(tempfile.mkdtemp()); os.environ["FAKE_DIR"] = str(self.d)
        run.CLAUDE = str(Path(__file__).with_name("fake_claude.py"))
        run.STATE, run.REPORT = self.d / "state.json", self.d / "REPORT.md"
        run.Runner.notify = lambda s, text: self.alerts.append(text)  # never the real desktop
        self.alerts = []; run.EXTRA["stops"] = []  # approval has its own tests
        run.CFG.update(max_waiting_approvals=3, reply_minutes=30, max_features_per_run=None, local_commits=False, pause_at_usage=0.9)
        envs.FEATURES = self.d / "features"
        envs.Stack, envs.ai_spend = FakeStack, lambda e: 0.0
        self.bad = []
        envs.checks = lambda e, c=None: self.bad.pop(0) if self.bad else {}
        envs.changed = lambda e, whole=False: {r: ["x"] for r in envs.REPOS}
        envs.assert_untouched = lambda e: None
        envs.discard = lambda e: True
        def create(fid, slug, base=None):
            (self.d / fid).mkdir(exist_ok=True)
            return {"ws": str(self.d / fid), "branch": "feat/" + slug, "db": "x", "bases": {r: "c0" for r in envs.REPOS}}
        envs.create = create
        def sh(cmd, **k):
            w = self.d / "work" / cmd[-1]; w.mkdir(parents=True, exist_ok=True); return str(w) + "\n"
        envs.sh = sh
        self.r = run.Runner()
    def tearDown(self):
        self.r.shutdown()
        if getattr(self.r, "t", None): self.r.t.join(10)
    def flag(self, name, text=""): (self.d / name).write_text(text)
    def calls(self): return [json.loads(x) for x in (self.d / "calls.log").read_text().splitlines()]
    def go(self, until, secs=25, r=None):
        r = r or self.r
        if not getattr(r, "t", None): r.t = threading.Thread(target=r.loop, daemon=True); r.t.start()
        end = time.time() + secs
        while time.time() < end:
            if until(r): return
            time.sleep(0.05)
        self.fail(f"timed out: {r.phase} {r.s['paused']} {r.s['events'][-6:]}")
    def st(self, fid, r=None): return (r or self.r).s["features"].get(fid, {}).get("status")
    def only(self, n): run.CFG["max_features_per_run"] = n

    def test_order_models_and_dependencies(self):
        run.CFG["tiers"] = ["Must have"]; self.go(lambda r: self.st("MV2-003") == "built")
        self.assertEqual(self.st("MV2-001"), "ready")  # waits for MV2-002 to be merged
        self.assertEqual(self.st("MV2-072"), "in_progress")
        c = [x for x in self.calls() if "mv2-002" in x["f"]]
        self.assertEqual([x["name"] for x in c][:2], ["brainstorm", "planner"])
        self.assertTrue(all(("opus" in x["model"]) == (x["name"] in ("brainstorm", "planner")) for x in c))
        self.r.action({"action": "approve", "feature": "MV2-002"}); self.assertIsNone(self.r.action({"action": "merged", "feature": "MV2-002"}))
        self.go(lambda r: self.st("MV2-001") == "built")

    def test_explain_is_read_only_and_leaves_the_agent_alone(self):
        self.only(1); self.go(lambda r: self.st("MV2-002") == "built"); f = self.r.s["features"]["MV2-002"]
        before, spent = json.dumps([f["agents"], f["steps"], f["round"], f["status"]]), f["spent"]
        ask = lambda **k: self.r.action({"action": "explain", "feature": "MV2-002", **k})
        done = lambda n: self.go(lambda r: len(f["asks"]) == n and not self.r.asking)
        self.assertIsNone(ask(text="Why {this}?")); self.assertIn("still being answered", ask(text="And that?")); done(1)
        self.assertIsNone(ask(text="And slower?", agent="planner")); done(2)
        self.assertIsNone(ask(text="Follow-up", agent="planner")); done(3)
        self.assertIn("no longer", ask(text="x", agent="nobody")); self.assertIn("Type", ask(text=" "))
        a = [json.loads(x) for x in (self.d / "asks.log").read_text().splitlines()]
        for x in a: self.assertEqual(x["args"][x["args"].index("--tools") + 1], "Read,Grep,Glob")
        self.assertIn("Why {this}?", a[0]["msg"]); self.assertNotIn("--resume", a[0]["args"]); self.assertIn("sonnet", " ".join(a[0]["args"]))
        self.assertIn("--fork-session", a[1]["args"]); self.assertIn(f["agents"]["planner"]["session"], a[1]["args"]); self.assertIn("opus", " ".join(a[1]["args"]))
        self.assertNotIn("--fork-session", a[2]["args"]); self.assertIn("--resume", a[2]["args"])
        self.assertEqual(before, json.dumps([f["agents"], f["steps"], f["round"], f["status"]])); self.assertGreater(f["spent"], spent)
        n = [x for x in run.panel.needs(self.r.s) if x["kind"] == "answer"]; self.assertEqual([x["now"] for x in n], [False])
        self.r.action({"action": "seen", "feature": "MV2-002"}); self.assertFalse([x for x in run.panel.needs(self.r.s) if x["kind"] == "answer"])

    def test_question_can_be_cancelled_and_survives_a_restart(self):
        self.only(1); self.go(lambda r: self.st("MV2-002") == "built"); f = self.r.s["features"]["MV2-002"]
        self.r.action({"action": "explain", "feature": "MV2-002", "text": "slow one"}); self.go(lambda r: r.asking.get("MV2-002")); self.r.save()
        again = run.Runner(idle=True); self.assertEqual(again.s["features"]["MV2-002"]["asks"][0]["state"], "failed")
        self.r.action({"action": "unask", "feature": "MV2-002"}); self.go(lambda r: not r.asking, 8)
        self.assertEqual((f["asks"][0]["state"], f["asks"][0]["error"]), ("failed", "You cancelled this question."))

    def test_reply_reaches_agent(self):
        self.only(1); self.flag("ask-brainstorm")
        self.go(lambda r: any(q["state"] == "open" for q in r.s["questions"]))
        self.r.action({"action": "answer", "id": self.r.s["questions"][0]["id"], "text": "B"})
        self.go(lambda r: self.st("MV2-002") == "built")
        self.assertIn("The user says: B", [x for x in self.calls() if x["name"] == "brainstorm"][1]["msg"])

    def test_timeout_uses_recommendation_and_reports_it(self):
        self.only(1); run.CFG["reply_minutes"] = 0.01; self.flag("ask-brainstorm")
        self.go(lambda r: run.REPORT.exists() and "Went with: A" in run.REPORT.read_text())

    def test_timeout_skip_parks_then_answer_brings_it_back(self):
        run.CFG["reply_minutes"] = 0.01; self.flag("ask-brainstorm", "skip")
        self.go(lambda r: self.st("MV2-002") == "waiting" and self.st("MV2-003") == "built")
        self.r.action({"action": "answer", "id": self.r.s["questions"][0]["id"], "text": "B"})
        self.go(lambda r: self.st("MV2-002") == "built")

    def test_builder_question_goes_to_planner(self):
        self.only(1); self.flag("ask-BE-1"); self.go(lambda r: self.st("MV2-002") == "built")
        self.assertEqual(self.r.s["questions"], [])
        self.assertIn("use B", [x for x in self.calls() if x["name"] == "BE-1"][1]["msg"])

    def test_limit_crash_and_missing_file_recover(self):
        self.only(1); self.flag("limit-brainstorm"); self.flag("nofile-planner")
        self.go(lambda r: self.st("MV2-002") == "built", 40)

    def test_failed_checks_and_failed_cases_go_back_to_builder(self):
        self.only(1); self.bad = [{"backend: ruff": ["a:1:1: x"]}]; self.flag("fail-tester")
        self.go(lambda r: self.st("MV2-002") == "built")
        m = [x["msg"] for x in self.calls() if x["name"] == "BE-1"]
        self.assertTrue(any("a:1:1" in x for x in m) and any("boom" in x for x in m))

    def test_budget_stop_ends_testing_only(self):
        self.only(1); self.flag("budget-tester"); self.go(lambda r: run.REPORT.exists() and "NOT FINISHED" in run.REPORT.read_text())

    def test_message_to_running_agent_and_skip(self):
        self.only(1); self.flag("hang-FE-1")
        self.go(lambda r: ("MV2-002", "FE-1") in r.live and r.logs.get(("MV2-002", "FE-1")))
        self.assertIsNone(self.r.action({"action": "message", "feature": "MV2-002", "agent": "FE-1", "text": "hello"}))
        self.go(lambda r: self.st("MV2-002") == "built")
        self.assertIn("hello", (self.d / "heard").read_text())

    def test_skip_while_running(self):
        self.only(1); self.flag("hang-planner")
        self.go(lambda r: r.logs.get(("MV2-002", "planner")))
        self.r.action({"action": "skip", "feature": "MV2-002"})
        self.go(lambda r: self.st("MV2-002") == "skipped" and self.st("MV2-003") == "built")

    def test_restart_continues_same_session(self):
        self.only(1); self.flag("hang-planner")
        self.go(lambda r: r.logs.get(("MV2-002", "planner")))
        self.r.shutdown(); self.r.t.join(10)
        r2 = run.Runner(); self.go(lambda r: self.st("MV2-002", r2) == "built", r=r2)
        p = [x for x in self.calls() if x["name"] == "planner"]
        self.assertTrue(p[1]["resume"]); self.assertEqual(sum(x["name"] == "brainstorm" for x in self.calls()), 1)
        r2.shutdown(); r2.t.join(10)

    def test_undelivered_answer_survives_restart(self):
        self.only(1); self.flag("ask-brainstorm")
        self.go(lambda r: any(q["state"] == "open" for q in r.s["questions"]))
        self.r.s["limit"]["until"] = time.time() + 3600  # the answer is given, but cannot be sent yet
        self.r.action({"action": "answer", "id": self.r.s["questions"][0]["id"], "text": "B"})
        time.sleep(0.5); self.r.shutdown(); self.r.t.join(10)
        self.assertEqual(len([x for x in self.calls() if x["name"] == "brainstorm"]), 1)
        r2 = run.Runner(); r2.s["limit"]["until"] = 0
        self.go(lambda r: self.st("MV2-002", r2) == "built", r=r2)
        self.assertIn("The user says: B", [x for x in self.calls() if x["name"] == "brainstorm"][1]["msg"]); r2.shutdown(); r2.t.join(10)

    def test_queued_message_survives_restart(self):
        self.only(1); self.bad = [{"backend: ruff": ["a:1:1: x"]}]; real = envs.checks
        def checks(e, c=None):
            self.r.s["limit"]["until"] = time.time() + 3600; return real(e)
        self.r.s["baseline"]["c0|c0"] = {}
        envs.changed = lambda e, whole=False: {r: ["x"] for r in envs.REPOS}; envs.checks = checks
        # check_and_fix waits at the gate; release it once, then hold the fix message back
        self.go(lambda r: "running lint" in r.phase)
        self.r.shutdown(); self.r.t.join(10); envs.checks = real; self.bad = [{"backend: ruff": ["a:1:1: x"]}]
        r2 = run.Runner(); r2.s["limit"]["until"] = 0
        self.go(lambda r: self.st("MV2-002", r2) == "built", r=r2)
        self.assertTrue(any("a:1:1" in x["msg"] for x in self.calls() if x["name"] == "BE-1")); r2.shutdown(); r2.t.join(10)

    def test_testing_budget_covers_change_rounds(self):
        self.go(lambda r: self.st("MV2-002") == "built")
        self.r.s["features"]["MV2-002"]["agents"]["tester"]["cost"] = 1.3
        self.r.action({"action": "revise", "feature": "MV2-002", "text": "x"})
        self.go(lambda r: self.r.s["features"]["MV2-002"]["round"] == 1 and self.st("MV2-002") == "built")
        self.assertIn("already used", self.r.s["features"]["MV2-002"]["result"]["test"]["incomplete"])

    def test_change_request_runs_another_round(self):
        self.go(lambda r: self.st("MV2-002") == "built")
        self.r.action({"action": "revise", "feature": "MV2-002", "text": "make it blue"})
        self.go(lambda r: self.r.s["features"]["MV2-002"]["round"] == 1 and self.st("MV2-002") == "built")
        self.assertTrue(any("make it blue" in x["msg"] or x["name"] == "tester-r1" for x in self.calls()))

    def test_page_shows_agent_states(self):
        self.only(1); self.flag("ask-BE-1"); self.flag("hang-FE-1"); states = {}
        def look(r):
            for a in r.view()["agents"]: states.setdefault(a["name"], set()).add(a["state"])
            if "working" in states.get("FE-1", ()): r.send(("MV2-002", "FE-1"), "go on")
            return self.st("MV2-002") == "built"
        self.go(look)
        self.assertIn("finished", states["brainstorm"])
        self.assertIn("working", states["FE-1"]); self.assertIn("standby", states["planner"]); self.assertIn("upcoming", states["tester"])

    def act(self, kind, fid=None, **k): return self.r.action({"action": kind, "feature": fid, **k})

    def test_pause_one_start_another_then_continue_same_session(self):
        self.flag("hang-planner"); self.r.s["auto"] = True
        self.go(lambda r: r.logs.get(("MV2-002", "planner")))
        self.assertIsNone(self.act("start", "MV2-003"))
        self.go(lambda r: self.st("MV2-003") == "built"); self.assertEqual(self.st("MV2-002"), "paused")
        self.assertIsNone(self.act("start", "MV2-002")); self.go(lambda r: self.st("MV2-002") == "built")
        c = [x["name"] for x in self.calls() if "mv2-002" in x["f"]]
        self.assertEqual(c.count("brainstorm"), 1); self.assertTrue([x for x in self.calls() if x["name"] == "planner" and "mv2-002" in x["f"]][1]["resume"])

    def test_queue_goes_first_and_backlog_can_be_off(self):
        self.r.s["auto"] = False; self.go(lambda r: "queue is empty" in r.phase)
        built = lambda: [f["id"] for f in sorted(self.r.s["features"].values(), key=lambda f: f["since"]) if f["status"] == "built"]
        self.act("pause"); self.assertIsNone(self.act("queue", features=["MV2-010", "MV2-011", "MV2-003"]))
        self.act("queue", "MV2-003", after=""); self.act("queue", "MV2-011", after="MV2-003"); self.act("resume")
        self.go(lambda r: len(built()) == 3); self.assertEqual(built(), ["MV2-003", "MV2-011", "MV2-010"])
        self.go(lambda r: "queue is empty" in r.phase); self.assertEqual(self.st("MV2-002"), "ready")

    def test_limit_does_not_stop_queued_tasks(self):
        self.only(1); self.go(lambda r: self.st("MV2-002") == "built" and "limit of 1" in r.phase)
        self.act("queue", "MV2-003"); self.go(lambda r: self.st("MV2-003") == "built" and "limit of 1" in r.phase)

    def test_dependency_needs_a_yes(self):
        self.r.s["auto"] = False; self.go(lambda r: "queue is empty" in r.phase)
        self.assertIn("waits for MV2-002", self.act("start", "MV2-001")); self.assertEqual(self.st("MV2-001"), "ready")
        self.assertIsNone(self.act("start", "MV2-001", force=True)); self.go(lambda r: self.st("MV2-001") == "built")

    def test_add_delete_restore(self):
        self.assertIsNone(self.r.action({"action": "add", "title": "My *own* task", "text": "Do {this}", "to": "queue"}))
        self.r.s["auto"] = False; self.go(lambda r: self.st("ADD-001") == "built")  # the queue is still ordered first
        self.assertIn("MV2-002", self.r.s["features"]); self.assertIn("title", self.act("add", title=" "))
        self.assertIsNone(self.act("delete", "MV2-002")); self.assertEqual(self.r.unmet(self.r.s["features"]["MV2-001"]), [])
        self.assertIsNone(self.act("restore", "MV2-002")); self.assertEqual(self.st("MV2-002"), "ready")
        self.act("delete", "ADD-001"); self.act("restore", "ADD-001"); self.assertEqual(self.st("ADD-001"), "built")

    def test_delete_and_hold_while_running(self):
        self.r.s["auto"] = False; self.flag("hang-planner"); self.go(lambda r: "queue is empty" in r.phase)
        self.act("start", "MV2-002"); self.go(lambda r: r.logs.get(("MV2-002", "planner")))
        self.assertIn("Pause it first", self.act("backlog", "MV2-002")); self.act("delete", "MV2-002")
        self.go(lambda r: self.st("MV2-002") == "deleted"); self.act("restore", "MV2-002"); self.assertEqual(self.st("MV2-002"), "paused")

    def test_build_anyway_and_notes_on_waiting_tasks(self):
        self.r.s["auto"] = False; self.flag("exists-brainstorm"); self.go(lambda r: "queue is empty" in r.phase)
        self.act("start", "MV2-002"); self.go(lambda r: self.st("MV2-002") == "already_done")
        self.act("start", "MV2-002"); self.go(lambda r: self.st("MV2-002") == "built")
        self.assertIn("build this anyway", self.r.s["features"]["MV2-002"]["note"])
        self.act("pause"); f = self.r.s["features"]["MV2-002"]
        self.act("revise", "MV2-002", text="one"); self.act("revise", "MV2-002", text="two"); self.assertEqual(f["feedback"], ["one\ntwo"])
        self.act("resume"); self.go(lambda r: f["round"] == 1 and f["status"] == "built")
        self.flag("hang-planner"); self.act("start", "MV2-003"); self.go(lambda r: r.logs.get(("MV2-003", "planner")))
        self.act("hold", "MV2-003"); self.go(lambda r: self.st("MV2-003") == "paused"); self.act("pause"); self.act("queue", "MV2-003")
        self.act("revise", "MV2-003", text="later"); g = self.r.s["features"]["MV2-003"]; self.assertEqual((g["feedback"], g["next_round"]), (["later"], True))
        self.act("resume"); self.go(lambda r: g["round"] == 1 and g["status"] == "built")

    def test_approve_then_merged(self):
        self.r.s["auto"] = False; self.go(lambda r: "queue is empty" in r.phase); f = self.r.s["features"]["MV2-002"]
        self.assertIn("not finished", self.act("approve", "MV2-002")); self.act("start", "MV2-002"); self.go(lambda r: self.st("MV2-002") == "built")
        self.assertIn("Approve", self.act("merged", "MV2-002")); self.assertEqual(f["status"], "built")
        self.assertIsNone(self.act("approve", "MV2-002")); self.assertEqual(self.r.unmet(self.r.s["features"]["MV2-001"]), ["MV2-002"])
        self.assertIsNone(self.act("merged", "MV2-002")); self.assertEqual((f["status"], self.r.unmet(self.r.s["features"]["MV2-001"])), ("merged", []))
        self.act("reopen", "MV2-002"); self.assertEqual(f["status"], "approved"); self.act("reopen", "MV2-002"); self.assertEqual(f["status"], "built")
        self.act("approve", "MV2-002"); self.act("merged", "MV2-002"); self.act("delete", "MV2-002"); self.act("restore", "MV2-002"); self.assertEqual(f["status"], "merged")

    def names(self, fid="mv2-002"): return [x["name"] for x in self.calls() if fid in x["f"]]
    def gated(self, fid="MV2-002", r=None): g = (r or self.r).s["features"].get(fid, {}).get("gate"); return bool(g and not g["answer"])

    def test_brainstorm_waits_for_ok_and_can_be_changed(self):
        run.EXTRA["stops"] = ["brainstorm"]; self.go(lambda r: self.gated()); time.sleep(0.4)
        self.assertEqual(self.names(), ["brainstorm"]); need = self.r.view()["needs"]; self.assertEqual([(x["kind"], x["now"], x["feature"]) for x in need], [("approve", True, "MV2-002")])
        self.assertEqual(need[0]["sum"]["features"], ["Do X"]); self.assertEqual(len(self.alerts), 1)
        self.assertIsNone(self.act("change", "MV2-002", text="why not Y?")); self.go(lambda r: len(self.names()) == 2 and self.gated())
        self.assertIn("why not Y?", self.calls()[-1]["msg"]); self.assertTrue(self.calls()[-1]["resume"])
        self.assertIsNone(self.act("ok", "MV2-002", text="keep it small")); self.act("stops", "MV2-002"); self.go(lambda r: self.st("MV2-002") == "built")
        self.assertIn("keep it small", [x for x in self.calls() if x["name"] == "planner"][0]["msg"]); self.assertEqual(self.names().count("brainstorm"), 2)

    def test_no_reply_is_never_a_yes(self):
        run.EXTRA["stops"] = ["brainstorm"]; run.CFG.update(reply_minutes=0.005, max_waiting_approvals=2)
        self.go(lambda r: "need your OK before" in r.phase); time.sleep(0.5); self.assertEqual(sum(f["status"] == "waiting" for f in self.r.s["features"].values()), 2)
        self.assertNotIn("planner", [x["name"] for x in self.calls()]); run.CFG["reply_minutes"] = 30
        self.act("ok", "MV2-003"); self.go(lambda r: self.st("MV2-003") == "built"); self.assertEqual(self.st("MV2-002"), "waiting")

    def test_ok_given_while_stopped_survives_restart(self):
        run.EXTRA["stops"] = ["brainstorm"]; self.go(lambda r: self.gated()); self.r.shutdown(); self.r.t.join(10)
        self.r = run.Runner(idle=True); self.assertTrue(self.gated()); self.assertIsNone(self.act("ok", "MV2-002")); self.r.shutdown()
        self.r = run.Runner(); self.go(lambda r: self.st("MV2-002") == "built"); self.assertEqual(self.names().count("brainstorm"), 1)

    def test_other_stops_inputs_and_skips(self):
        self.r.s["auto"] = False; self.go(lambda r: "queue is empty" in r.phase)
        self.act("stops", "MV2-002", stops=["plan", "build", "checks"], skips=["test"]); self.act("input", "MV2-002", before="build", text="use blue"); self.act("input", "MV2-002", before="checks", text="tidy up")
        self.act("start", "MV2-002"); f = self.r.s["features"]["MV2-002"]
        for step in ("plan", "build", "checks"):
            self.go(lambda r: self.gated() and f["gate"]["step"] == step); self.assertIsNone(self.act("ok", "MV2-002"))
        self.go(lambda r: self.st("MV2-002") == "built"); m = [x for x in self.calls() if x["name"] in ("BE-1", "FE-1")]
        self.assertEqual(sum("use blue" in x["msg"] for x in m), 2); self.assertEqual(sum("tidy up" in x["msg"] for x in m), 2); self.assertNotIn("tester", self.names())
        self.assertIn("skip testing", f["result"]["test"]["incomplete"]); self.assertTrue(all(x["to"] for x in f["inputs"]))

    def test_redo_from_plan_keeps_brainstorm(self):
        self.r.s["auto"] = False; self.go(lambda r: "queue is empty" in r.phase); self.act("start", "MV2-002"); self.go(lambda r: self.st("MV2-002") == "built")
        self.assertIsNone(self.act("redo", "MV2-002", step="plan", text="simpler")); self.go(lambda r: len(self.names()) >= 9 and self.st("MV2-002") == "built")
        self.assertEqual((self.names().count("brainstorm"), self.names().count("planner")), (1, 2)); self.assertIn("simpler", [x for x in self.calls() if x["name"] == "planner"][1]["msg"])

    # ---- steps the user did ----
    def quiet(self): self.r.s["auto"] = False; self.go(lambda r: "queue is empty" in r.phase); return self.r.s["features"]["MV2-002"]
    def held(self, n):
        """MV2-002, put on hold once `n` agents have worked."""
        f = self.quiet(); self.flag("hang-" + n); self.act("start", "MV2-002"); self.go(lambda r: any(k[1] == n for k in r.live) and not (self.d / ("hang-" + n)).exists()); self.assertIn("Pause", self.act("mark", "MV2-002", step="build")); self.act("hold", "MV2-002"); self.go(lambda r: f["status"] == "paused" and not r.current); return f
    def steps(self): return {x["id"]: (x["state"], x.get("by")) for x in self.r.task("MV2-002")["steps"]}

    def test_marked_build_goes_straight_to_the_checks(self):
        f = self.held("BE-1"); n = len(self.calls()); self.assertEqual(self.r.markable(f)[1]["test"], ["build", "checks", "test"]); self.assertIsNone(self.act("mark", "MV2-002", step="build", text="wrote it in VS Code")); time.sleep(0.3)
        self.assertEqual((f["status"], len(self.calls()), self.steps()["build"], self.steps()["checks"][0]), ("paused", n, ("done", "you"), "now")); self.bad = [{"backend: ruff": ["a:1:1: x"]}]
        self.act("start", "MV2-002"); self.go(lambda r: f["status"] == "built"); m = self.calls()[n:]; self.assertEqual([x["name"] for x in m], ["BE-1", "tester"]); self.assertIn("did these steps", self.r.by_hand(f)); self.assertIn("wrote it in VS Code", self.r.by_hand(f)); self.assertEqual(f["result"]["by"], [])

    def test_marked_to_the_end_is_ready_for_review_without_agents(self):
        f = self.held("BE-1"); n = len(self.calls()); self.r.s["paused"] = run.IDLE; self.assertIsNone(self.act("mark", "MV2-002", step="test")); self.assertEqual((f["status"], len(self.calls()), f["result"]["by"], f["result"]["test"]), ("built", n, ["checks", "test"], {}))
        self.r.report(); self.assertIn("Checks: done by you", run.REPORT.read_text()); self.assertIn("Test: done by you", run.REPORT.read_text())
        self.assertIsNone(self.act("unmark", "MV2-002", step="checks")); self.assertEqual((f["status"], list(f["marked"]), f["result"], self.steps()["checks"][0]), ("paused", ["0-build"], None, "now"))

    def test_marked_plan_still_gets_builders_and_undo_brings_the_planner_back(self):
        f = self.quiet(); self.assertEqual(list(self.r.markable(f)[1]), ["brainstorm", "plan"]); self.assertIn("cannot", self.act("mark", "MV2-002", step="build")); self.act("mark", "MV2-002", step="plan"); self.assertEqual(self.steps()["setup"][0], "next")
        self.act("unmark", "MV2-002", step="plan"); self.assertNotIn("plan-0", f["steps"]); self.assertIn("spec", f["steps"]); self.act("mark", "MV2-002", step="plan"); self.act("unmark", "MV2-002", step="brainstorm"); self.assertEqual((f["steps"], f["passed"], f["marked"]), ({}, [], {}))
        self.act("mark", "MV2-002", step="plan"); self.act("start", "MV2-002"); self.go(lambda r: f["status"] == "built" and not r.current); self.assertEqual(sorted(self.names()), ["BE-1", "FE-1", "tester"]); self.assertIn("instead", self.act("unmark", "MV2-002", step="plan"))
        self.act("redo", "MV2-002", step="plan"); self.go(lambda r: "planner" in self.names() and f["status"] == "built" and not r.current); self.assertEqual(list(f["marked"]), ["0-brainstorm"])

    def test_marks_survive_a_restart_and_end_with_the_round(self):
        f = self.held("BE-1"); self.act("mark", "MV2-002", step="checks"); g = run.Runner(idle=True).s["features"]["MV2-002"]; self.assertEqual(list(g["marked"]), ["0-build", "0-checks"]); self.act("start", "MV2-002"); self.go(lambda r: f["status"] == "built")
        self.assertEqual(self.names()[-1], "tester"); self.assertEqual((f["result"]["by"], f["result"]["unchecked"]), (["checks"], True)); n = len(self.calls()); self.act("revise", "MV2-002", text="more"); self.go(lambda r: f["status"] == "built" and f["round"] == 1)
        self.assertEqual(sorted({x["name"] for x in self.calls()[n:]}), ["BE-1-r1", "FE-1-r1", "planner", "tester-r1"]); self.assertEqual(f["result"]["by"], [])

    def test_a_change_round_with_nothing_to_build(self):  # as happened to MV2-054
        f = self.quiet(); self.act("start", "MV2-002"); self.go(lambda r: f["status"] == "built" and not r.current); old = f["result"]; f.update(round=1, status="failed", note="the plan has no lanes to build", skips=["checks", "test"]); f["steps"]["plan-1"] = {"status": "done", "waves": []}
        f["trail"].append({"step": "plan", "text": "", "at": time.time(), "end": time.time()}); n = len(self.calls()); self.assertEqual(self.r.markable(f)[1]["plan"], ["plan", "build"]); self.assertIsNone(self.act("mark", "MV2-002", step="plan")); self.assertEqual((f["status"], f["note"], f["result"], len(self.calls())), ("built", "", {**old, "answer": "Nothing had to change."}, n))

    def test_a_change_that_needs_no_code_comes_back_for_review(self):
        f = self.quiet(); self.act("start", "MV2-002"); self.go(lambda r: f["status"] == "built" and not r.current); old = f["result"]; n = len(self.calls()); self.flag("nothing-planner"); self.act("revise", "MV2-002", text="Fix this"); self.go(lambda r: f["round"] == 1 and f["status"] == "built" and not r.current)
        self.assertEqual([x["name"] for x in self.calls()[n:]], ["planner"]); self.assertEqual(f["result"], {**old, "answer": "It already works that way"}); self.assertEqual(self.alerts, [])
        n = len(self.calls()); self.act("revise", "MV2-002", text="Now add y"); self.go(lambda r: f["round"] == 2 and f["status"] == "built" and not r.current); self.assertIn("tester-r2", [x["name"] for x in self.calls()[n:]]); self.assertNotIn("answer", f["result"])
        f.update(round=3, status="failed", note="the plan has no lanes to build"); f["steps"]["plan-3"] = {"status": "done", "waves": [], "summary": "As decided"}; self.r.save()
        g = run.Runner(idle=True).s["features"]["MV2-002"]; self.assertEqual((g["status"], g["note"], g["result"]["answer"]), ("built", "", "As decided"))  # stuck in an earlier version

    def test_a_first_plan_without_work_is_still_a_failure(self):
        f = self.quiet(); self.flag("nothing-planner"); self.act("start", "MV2-002"); self.go(lambda r: f["status"] == "failed"); self.assertIn("no lanes", f["note"])

    def test_marking_answers_what_was_waiting(self):
        self.r.s["auto"] = False; f = self.r.new_feature("MV2-900", "T", "Must have", "**MV2-900 T** x"); (self.d / "w").mkdir(); f.update(status="waiting", work=str(self.d / "w"), env=envs.create("MV2-900", "t"), gate={"key": "0-brainstorm", "step": "brainstorm", "since": 1, "answer": None, "text": "", "n": 0})
        f["steps"]["spec"] = {"status": "done", "verdict": "build", "summary": "S"}; self.r.s["features"]["MV2-900"] = f; self.r.s["order"].append("MV2-900"); self.assertIsNone(self.act("mark", "MV2-900", step="brainstorm")); self.assertEqual((f["gate"], f["status"], f["passed"]), (None, "paused", ["0-brainstorm"]))
        self.act("unmark", "MV2-900", step="brainstorm"); self.assertEqual((f["steps"]["spec"]["summary"], f["passed"]), ("S", []))

    def test_message_to_idle_agent_waits_for_its_turn(self):
        self.only(1); self.flag("hang-FE-1"); self.go(lambda r: ("MV2-002", "FE-1") in r.live and r.logs.get(("MV2-002", "FE-1")))
        self.assertIsNone(self.act("message", "MV2-002", agent="tester", text="check mobile")); self.act("message", "MV2-002", agent="FE-1", text="go")
        self.go(lambda r: self.st("MV2-002") == "built"); self.assertIn("check mobile", [x for x in self.calls() if x["name"] == "tester"][0]["msg"])

    def test_old_state_is_upgraded_without_asking_again(self):
        self.go(lambda r: self.st("MV2-002") == "built"); self.r.shutdown(); self.r.t.join(10); s = json.loads(run.STATE.read_text())
        for f in [*s["features"].values(), s["triage"]]:
            for k in run.EXTRA: f.pop(k)
        s["features"]["MV2-003"].update(status="approved", merged=True, before="built"); run.STATE.write_text(json.dumps(s)); run.EXTRA["stops"] = ["brainstorm"]
        self.r = run.Runner(idle=True); f = self.r.s["features"]; self.assertEqual(f["MV2-002"]["passed"], ["0-brainstorm"]); self.assertEqual(f["MV2-003"]["status"], "merged"); self.assertEqual(f["MV2-001"]["stops"], ["brainstorm"])
        self.r.view(); self.r.task("MV2-002"); self.r.usage_view()

    def test_alerts_only_for_what_needs_you(self):
        self.only(1); self.act("pause"); self.act("resume"); self.go(lambda r: self.st("MV2-002") == "built"); self.r.note_limit({"unifiedWindows": {"five_hour": {"utilization": 0.95, "resetsAt": time.time() + 60}}})
        self.assertEqual(self.alerts, []); self.assertEqual([(x["kind"], x["now"]) for x in self.r.view()["needs"]], [("review", False)])
        self.r.pause("Claude is signed out."); time.sleep(0.2); self.assertEqual(len(self.alerts), 1); self.assertTrue(self.r.view()["needs"][0]["now"])

    def test_stopped_until_started_and_events(self):
        self.r = run.Runner(idle=True); self.r.t = threading.Thread(target=self.r.loop, daemon=True); self.r.t.start()
        time.sleep(0.4); self.assertFalse((self.d / "calls.log").exists()); self.assertTrue(self.r.view()["idle"])
        self.act("resume"); self.go(lambda r: self.st("MV2-002") == "built"); self.act("stop")
        text = "\n".join(self.r.s["events"]); self.assertIn("Building started by you", text); self.assertIn("Building stopped by you", text); self.assertTrue(self.r.relaunch)

    def test_pause_and_delete_work_while_stopped(self):
        self.r.s["auto"] = False; self.flag("hang-planner"); self.go(lambda r: "queue is empty" in r.phase)
        self.act("start", "MV2-002"); self.go(lambda r: r.logs.get(("MV2-002", "planner"))); self.r.shutdown(); self.r.t.join(10)
        n = len(self.calls()); self.r = run.Runner(idle=True); self.r.t = threading.Thread(target=self.r.loop, daemon=True); self.r.t.start()
        self.assertEqual(self.st("MV2-002"), "building"); self.assertIsNone(self.act("hold", "MV2-002")); self.assertEqual(self.st("MV2-002"), "paused")
        self.r.s["features"]["MV2-002"]["status"] = "building"; self.act("delete", "MV2-002"); self.assertEqual(self.st("MV2-002"), "deleted")
        time.sleep(0.3); self.assertEqual(len(self.calls()), n)
        self.act("restore", "MV2-002"); self.act("start", "MV2-002"); self.go(lambda r: self.st("MV2-002") == "built")

if __name__ == "__main__":
    unittest.main()
