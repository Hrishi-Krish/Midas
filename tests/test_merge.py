"""Merge requests, against throwaway git servers on disk; and token counting. Never contacts GitLab."""
import json, os, subprocess, sys, tempfile, time, unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import envs, run, usage

def git(d, *a): return subprocess.run(["git", "-C", str(d), *a], check=True, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout

class Merge(unittest.TestCase):
    def setUp(self):
        self.d = Path(tempfile.mkdtemp()); run.STATE, run.REPORT = self.d / "state.json", self.d / "R.md"; self.alerts = []
        run.Runner.notify = lambda s, t: self.alerts.append(t); envs.slim = lambda e: None
        for k, v in {"GIT_AUTHOR_NAME": "T", "GIT_AUTHOR_EMAIL": "t@example.com", "GIT_COMMITTER_NAME": "T", "GIT_COMMITTER_EMAIL": "t@example.com"}.items(): os.environ[k] = v
        ws, bases = self.d / "ws", {}
        for repo in envs.REPOS:
            bare = self.d / (repo + ".git"); git(self.d, "init", "-q", "--bare", "-b", "development", str(bare)); git(bare, "config", "receive.advertisePushOptions", "true")
            hook = bare / "hooks/post-receive"; hook.write_text(f'#!/bin/bash\nenv | grep GIT_PUSH_OPTION >> {self.d}/options\necho "View merge request for x:"\necho "  https://git.example.com/m/{repo}/-/merge_requests/7"\n'); hook.chmod(0o755)
            w = ws / repo; w.parent.mkdir(exist_ok=True); git(self.d, "clone", "-q", str(bare), str(w)); (w / "a.txt").write_text("1\n"); (w / "old.txt").write_text("x\n"); (w / ".gitignore").write_text(".env\n")
            git(w, "add", "."); git(w, "commit", "-qm", "base"); git(w, "push", "-q", "origin", "HEAD:development"); git(w, "fetch", "-q"); git(w, "checkout", "-qb", "feat/x"); bases[repo] = git(w, "rev-parse", "HEAD").strip()
        self.be = ws / envs.REPOS[0]; (self.be / "a.txt").write_text("2\n"); (self.be / "old.txt").unlink(); (self.be / "naïve new.py").write_text("n\n")
        for bad in (".env", "server.pem", "CLAUDE.md", ".env.production"): (self.be / bad).write_text("SECRET\n")
        (self.be / ".env.example").write_text("K=\n"); (self.be / ".gitignore").write_text(".env\nmine\n")
        self.r = run.Runner(idle=True); f = self.r.new_feature("MV2-900", "Merge me", "Must have", "**MV2-900 Merge me** text"); f.update(status="built", work=str(self.d), env={"ws": str(ws), "branch": "feat/x", "db": "x", "bases": bases})
        self.r.s["features"]["MV2-900"] = self.f = f; self.r.s["order"].append("MV2-900")
    def act(self, kind, **k): return self.r.action({"action": kind, "feature": "MV2-900", **k})

    def test_a_copied_conversation_is_not_counted_twice(self):
        import tempfile, usage
        d = Path(tempfile.mkdtemp()); (d / "logs").mkdir()
        rows = lambda s, cost, n: [{"type": "system", "subtype": "init", "session_id": s}, {"type": "assistant", "message": {"id": s + str(n), "usage": {"input_tokens": 100}, "content": []}},
                                   {"type": "result", "total_cost_usd": cost, "modelUsage": {"m": {"inputTokens": n}}, "duration_ms": 5}]
        put = lambda name, *xs: (d / "logs" / name).open("a").write("\n".join(json.dumps(x) for x in xs) + "\n")
        put("planner.jsonl", {"type": "autobuild", "step": "plan-0"}, *rows("a", 8.0, 1000)); u = usage.Usage(); u.refresh({"T": {"work": str(d)}})
        put("explain-planner.jsonl", {"type": "autobuild", "step": "explain", "base": u.session("T", "a")}, *rows("b", 8.5, 1200), {"type": "autobuild", "step": "explain", "base": None}, *rows("b", 8.6, 1250))
        u.refresh({"T": {"work": str(d)}})
        self.assertEqual([round(x["cost"], 2) for x in u.runs if x["step"] == "explain"], [0.5, 0.1]); self.assertEqual(u.totals["T"]["tokens"], 1250)

    # ---- committing and pushing ----
    def seen(self): return self.r.changes("MV2-900")["repos"]
    def commit(self, drop=(), msg="feat(x): do it", **k):
        return self.r.action({"action": "commit", "feature": "MV2-900", "repos": {r: {"files": [x["file"] for x in v["files"] if x["file"] not in drop], "print": v["print"], "message": msg} for r, v in self.seen().items()}, **k})
    def push(self, *repos):
        why = self.act("push", shas={r: git(self.d / "ws" / r, "rev-parse", "HEAD").strip() for r in repos or ["mimir-backend"]}); end = time.time() + 15
        while self.f["git"]["busy"] and time.time() < end: time.sleep(0.05)
        return why
    def undo(self, repo="mimir-backend"): return self.act("undo", repo=repo, sha=git(self.d / "ws" / repo, "rev-parse", "HEAD").strip())
    def count(self, where, span): return int(git(where, "rev-list", "--count", span))

    def test_commit_then_push_and_mark(self):
        v = self.seen()["mimir-backend"]; rows = {x["file"]: x for x in v["files"]}
        self.assertEqual({k: x["st"] for k, x in rows.items()}, {".env.example": "A", "a.txt": "M", "naïve new.py": "A", "old.txt": "D"}); self.assertIn("+n", rows["naïve new.py"]["patch"]); self.assertIn("-x", rows["old.txt"]["patch"])
        self.assertEqual((rows["a.txt"]["add"], rows["a.txt"]["del"]), (1, 1)); self.assertEqual(sorted(v["out"]), [".env.production", ".gitignore", "CLAUDE.md", "server.pem"]); self.assertEqual(git(self.be, "diff", "--cached", "--name-only"), "")
        self.assertIsNone(self.commit(msg="feat(x): do it\n\n# kept as written")); self.assertEqual(git(self.be, "log", "-1", "--format=%B").strip(), "feat(x): do it\n\n# kept as written")
        self.assertEqual(git(self.d / "mimir-backend.git", "branch", "--list", "feat/x"), "")  # nothing left this computer
        self.assertIn("Approve", self.push()); self.act("approve"); self.r.look(self.f); self.assertEqual([x["kind"] for x in self.r.view()["needs"]], ["save"]); self.assertIsNone(self.push())
        names = git(self.d / "mimir-backend.git", "-c", "core.quotepath=off", "diff", "--name-status", "development", "feat/x"); self.assertEqual(sorted(x.split("\t")[1] for x in names.splitlines()), [".env.example", "a.txt", "naïve new.py", "old.txt"])
        self.assertFalse((self.d / "options").exists() and "merge_request" in (self.d / "options").read_text())  # merge requests are the user's to open
        g = self.r.task("MV2-900")["git"]["repos"]["mimir-backend"]; self.assertEqual((g["link"], g["commits"][0]["pushed"], g["left"], g["undo"]), ("https://git.example.com/m/mimir-backend/-/merge_requests/7", True, {}, None))
        self.assertEqual([x["kind"] for x in self.r.view()["needs"]], ["merge"]); dev = git(self.d / "mimir-backend.git", "rev-parse", "development"); self.assertEqual(dev, git(self.be, "rev-parse", "origin/development"))
        self.assertIsNone(self.act("merged")); self.assertEqual(self.f["status"], "merged")

    def test_only_what_was_ticked_and_seen(self):
        self.assertIsNone(self.commit(drop=("naïve new.py", "old.txt"))); self.assertEqual([x["file"] for x in self.seen()["mimir-backend"]["files"]], ["naïve new.py", "old.txt"])
        old = self.seen; v = old(); (self.be / "naïve new.py").write_text("sneaked in\n"); self.seen = lambda: v; self.assertIn("changed since", self.commit()); self.seen = old
        n = self.count(self.be, "origin/development..HEAD"); ask = lambda *fs: self.act("commit", repos={"mimir-backend": {"files": fs, "print": self.seen()["mimir-backend"]["print"], "message": "x"}})
        for bad in ("server.pem", ".env", "../../state.json", "a.txt"): self.assertIn("changed since", ask(bad))
        self.assertIn("message", self.commit(msg="  ")); self.assertEqual(self.count(self.be, "origin/development..HEAD"), n)

    def test_file_names_are_not_patterns(self):
        for n in ("[id].tsx", "i.tsx", "*.md", "b.md"): (self.be / n).write_text("1\n")
        self.assertIsNone(self.commit(drop=("i.tsx", "b.md"))); self.assertEqual([x["file"] for x in self.seen()["mimir-backend"]["files"]], ["b.md", "i.tsx"])

    def test_undo_keeps_the_work_and_agents_can_go_on(self):
        before = {x["file"]: x["patch"] for x in self.seen()["mimir-backend"]["files"]}; self.commit(msg="feat: first\n\nbody"); self.assertIsNone(self.undo())
        v = self.seen()["mimir-backend"]; self.assertEqual({x["file"]: x["patch"] for x in v["files"]}, before); self.assertEqual(v["message"], "feat: first\n\nbody"); envs.assert_untouched(self.f["env"]); self.assertIn("Only the last", self.undo())
        self.commit(); envs.assert_untouched(self.f["env"]); (self.be / "a.txt").write_text("3\n"); git(self.be, "commit", "-qam", "by hand"); self.assertIn("not made in Midas", self.undo())
        self.f["steps"]["spec"] = {}; self.act("revise", text="more"); self.assertEqual((self.f["status"], self.f["round"]), ("ready", 1)); envs.assert_untouched(self.f["env"]); self.assertIn("Agents", self.commit_any())
    def commit_any(self): return self.act("commit", repos={"mimir-backend": {"files": ["a.txt"], "print": "", "message": "x"}})

    def test_no_undo_after_push_and_later_commits_join_the_branch(self):
        self.commit(); self.act("approve"); self.push(); self.assertIn("already on GitLab", self.undo()); self.f["steps"]["spec"] = {}; self.act("revise", text="more"); self.f["status"] = "built"
        (self.be / "a.txt").write_text("4\n"); self.assertIn("a.txt", envs.changed(self.f["env"], whole=True)["mimir-backend"]); self.commit(); self.act("approve"); self.assertIsNone(self.push()); self.assertEqual(self.count(self.d / "mimir-backend.git", "development..feat/x"), 2)

    def test_push_refuses_what_was_not_seen_and_never_forces(self):
        self.commit(); self.act("approve"); self.assertIn("changed since", self.act("push", shas={"mimir-backend": "0" * 40})); self.push(); bare = self.d / "mimir-backend.git"
        other = self.d / "other"; git(self.d, "clone", "-q", "-b", "feat/x", str(bare), str(other)); (other / "b.txt").write_text("b\n"); git(other, "add", "."); git(other, "commit", "-qm", "colleague"); git(other, "push", "-q"); top = git(bare, "rev-parse", "feat/x")
        (self.be / "a.txt").write_text("5\n"); self.commit(); self.push(); self.assertIn("not here", self.f["git"]["error"]["mimir-backend"]); self.assertEqual(git(bare, "rev-parse", "feat/x"), top); self.r.look(self.f); self.assertTrue(self.f["git"]["error"])
        git(self.be, "stash", "-qu"); git(self.be, "pull", "-q", "--no-rebase", "--no-edit", "origin", "feat/x"); git(self.be, "push", "-q", "origin", "HEAD:feat/x"); self.r.look(self.f)  # sorted out by hand
        self.assertEqual(self.f["git"]["error"], {}); self.assertEqual([x["kind"] for x in self.r.view()["needs"]], ["merge"] if not self.f["git"]["sum"]["left"] else ["save"])

    def test_merged_and_the_branch_deleted_on_gitlab(self):
        self.commit(); self.act("approve"); self.push(); bare = self.d / "mimir-backend.git"; git(bare, "update-ref", "refs/heads/development", "feat/x"); git(bare, "branch", "-D", "feat/x"); git(self.be, "fetch", "-q", "--prune"); self.r.look(self.f)
        self.assertEqual((self.f["git"]["sum"]["local"], self.f["git"]["sum"]["pushed"]), (0, 1))

    def test_one_repo_fails_then_retry(self):
        fe = self.d / "ws/mimir-frontend"; (fe / "a.txt").write_text("3\n"); self.commit(); self.act("approve"); real = self.d / "mimir-frontend.git"; real.rename(self.d / "away"); self.push(*envs.REPOS)
        self.assertEqual(list(self.f["git"]["error"]), ["mimir-frontend"]); time.sleep(0.2); self.assertEqual(len(self.alerts), 1); self.assertEqual([x["kind"] for x in self.r.view()["needs"]], ["push"])
        (self.d / "away").rename(real); self.assertIsNone(self.push("mimir-frontend")); self.assertEqual(self.f["git"]["error"], {}); self.assertEqual(self.r.view()["features"][0]["git"]["sum"]["local"], 0)

    def test_committed_work_is_never_thrown_away(self):
        for r in envs.REPOS:
            for x in (self.d / "ws" / r).iterdir():
                if x.name in ("server.pem", "CLAUDE.md", ".env.production"): x.unlink()
        git(self.be, "checkout", "-q", ".gitignore"); self.commit(); self.assertEqual(envs.changed(self.f["env"]), {"mimir-backend": [], "mimir-frontend": []}); self.assertFalse(envs.discard(self.f["env"])); self.assertTrue(self.be.exists())

    def test_stopped_during_a_push(self):
        self.f["git"]["busy"] = True; self.r.save(); g = run.Runner(idle=True).s["features"]["MV2-900"]["git"]; self.assertFalse(g["busy"]); self.assertIn("Push again", g["error"]["push"])

    def test_a_task_from_the_earlier_version(self):
        self.f["mr"] = {"state": "open", "repos": {"mimir-backend": {"url": "https://g/1", "open": True}}}; del self.f["git"]; del self.f["env"]["bases"]["mimir-frontend"]; self.f["env"]["bases"]["mimir-frontend"] = "c"; run.STATE.write_text(json.dumps(self.r.s))
        f = run.Runner(idle=True).s["features"]["MV2-900"]; self.assertEqual(f["git"]["links"], {"mimir-backend": "https://g/1"}); self.assertEqual(f["env"]["start"], f["env"]["bases"])

    def test_drafts(self):
        import saving
        self.assertEqual(saving.drafts("Here you go\n=== mimir-backend\nfeat(a): b\n\nbody\n=== mimir-frontend ===\n```\nfix(c): d\n```\n"), {"mimir-backend": "feat(a): b\n\nbody", "mimir-frontend": "fix(c): d"})
        (self.be / "package-lock.json").write_text("noise\n" * 9); (self.be / "long.txt").write_text("y" * 9000); t = saving.digest(self.f["env"], "mimir-backend", ["package-lock.json", "long.txt", "server.pem"])
        self.assertIn("package-lock.json +9", t); self.assertNotIn("noise", t); self.assertNotIn("SECRET", t); self.assertLess(len(t), 7000)
        fake = self.d / "claude"; fake.write_text("#!/bin/sh\nread x; printf '%s' \"$x\" > " + str(self.d / "asked") + "\nprintf '%s\\n' '" + json.dumps({"type": "result", "is_error": False, "total_cost_usd": 0.01, "result": "=== mimir-backend\nfeat(x): drafted"}) + "'\n"); fake.chmod(0o755); run.CLAUDE = str(fake)
        self.assertIsNone(self.act("draft", repos={"mimir-backend": ["a.txt"]})); end = time.time() + 10
        while self.f["git"]["draft"]["state"] == "working" and time.time() < end: time.sleep(0.05)
        self.assertEqual(self.f["git"]["draft"]["text"], {"mimir-backend": "feat(x): drafted"}); self.assertNotIn("naïve", json.loads((self.d / "asked").read_text())["message"]["content"][0]["text"]); self.assertEqual(self.f["spent"], 0.01)

    def test_web_address(self):
        git(self.be, "remote", "set-url", "origin", "git@git.example.com:nxt/m/b.git"); self.assertEqual(envs.web_url(self.be), "https://git.example.com/nxt/m/b")

    def test_tokens_are_counted_once(self):
        logs = self.d / "logs"; logs.mkdir(); p = logs / "tester.jsonl"
        init = lambda sid: json.dumps({"type": "system", "subtype": "init", "session_id": sid}); said = lambda i, n: json.dumps({"type": "assistant", "message": {"id": i, "usage": {"input_tokens": n, "output_tokens": 1}, "content": []}})
        res = lambda n, out, c, ok=True: json.dumps({"type": "result", "is_error": not ok, "total_cost_usd": c, "duration_ms": 1000, "modelUsage": {"m": {"inputTokens": n, "outputTokens": out}}})
        mark = lambda k: json.dumps({"type": "autobuild", "step": k})
        u = usage.Usage(); go = lambda: (u.refresh({"T": {"work": str(self.d), "steps": []}}), [(x["step"], x["tok"]["fresh"], x["tok"]["out"], round(x["cost"], 2)) for x in u.runs])[1]
        p.write_text("\n".join([mark("test-0-0"), init("a"), said("1", 10), said("1", 10), res(10, 5, 0.1), mark("test-0-1"), init("a"), said("2", 20)]) + "\n"); self.assertEqual(go(), [("test", 10, 5, 0.1), ("retest", 20, 1, 0)])  # the second is still running
        with open(p, "a") as fh: fh.write("\n".join([mark("test-0-1"), init("a"), said("3", 30), res(60, 40, 0.4), mark("test-0-2"), init("b"), res(7, 7, 0.05)]) + "\n" + '{"half')
        self.assertEqual(go(), [("test", 10, 5, 0.1), ("retest", 20, 1, 0), ("retest", 30, 34, 0.3), ("retest", 7, 7, 0.05)]); self.assertEqual(u.totals["T"]["fresh"], 67); self.assertAlmostEqual(u.totals["T"]["cost"], 0.45)

if __name__ == "__main__":
    unittest.main()
