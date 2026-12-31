"""python3 -m unittest discover -s .claude/hooks"""
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unittest
import uuid
from pathlib import Path

import midas

HOOK = Path(midas.__file__)
SETTINGS = HOOK.parent.parent / "settings.json"


class Hooks(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.ws = Path(self.tmp.name).resolve()
        self.repo = self.ws / "Midas"
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        (self.repo / "ui").mkdir()
        self.page("const a=1")
        self.git("add", ".")
        self.commit("start")
        self.git("branch", "dev")
        self.git("switch", "-qc", "feature/x")
        self.id = str(uuid.uuid4())

    def tearDown(self):
        (midas.MARKS / self.id).unlink(missing_ok=True)
        self.tmp.cleanup()

    def git(self, *a):
        subprocess.run(["git", *a], cwd=self.repo, check=True, capture_output=True)

    def commit(self, text):
        self.git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "--allow-empty", "-m", text)

    def page(self, script):
        (self.repo / "ui/index.html").write_text(f"<p></p><script>{script}</script>")

    def hook(self, word, cwd=None, env=None, **more):
        d = {"session_id": self.id, "cwd": str(cwd or self.repo), **more}
        e = {k: v for k, v in os.environ.items() if not k.startswith("AUTOBUILD_")} | {"MIDAS_HOOK_DEBUG": "1"} | (env or {})
        r = subprocess.run([sys.executable, str(HOOK), word], input=json.dumps(d), capture_output=True, text=True, env=e)
        self.assertEqual((r.returncode, r.stderr), (0, ""))
        return json.loads(r.stdout) if r.stdout else None

    def begin(self, **k):
        out = self.hook("start", **k)
        past = time.time() - 5  # changes of the test come clearly after it
        os.utime(midas.MARKS / self.id, (past, past))
        return out

    def says(self, line):
        out = midas.judge(line, str(self.repo))
        return out and out[0]

    # ---- git ----
    def test_work_is_not_committed_on_dev(self):
        self.assertIsNone(self.says("git commit -m x"))
        self.git("switch", "-q", "dev")
        for line in ["git commit -m x", "git add . && git commit -am 'x'", f"cd / && git -C {self.repo} commit -m x", "A=1 git -c a.b=c commit",
                     "git commit -F - <<'EOF'\ntext\nEOF"]:
            self.assertEqual(self.says(line), "deny", line)
        for line in ["git switch -c feature/y && git commit -m x", "git checkout feature/x; git commit -m x", "git merge --no-ff feature/x",
                     "git status", "echo 'git commit'", "cat <<EOF\ngit commit -m x\nEOF"]:
            self.assertIsNone(self.says(line), line)

    def test_moving_to_dev_in_the_same_line_counts(self):
        self.assertEqual(self.says("git switch dev && git commit -m x"), "deny")

    def test_a_merge_on_dev_may_be_finished(self):
        self.git("switch", "-q", "dev")
        (self.repo / ".git/MERGE_HEAD").write_text(midas.git(self.repo, "rev-parse", "HEAD") + "\n")
        self.assertIsNone(self.says("git commit --no-edit"))

    def test_pushes(self):
        for line in ["git push --force", "git push -f origin feature/x", "git push --force-with-lease", "git push origin +feature/x"]:
            self.assertEqual(self.says(line), "deny", line)
        for line in ["git push origin main", "git push origin HEAD:main", "git switch main && git push"]:
            self.assertEqual(self.says(line), "ask", line)
        for line in ["git push", "git push -u origin feature/x", "git push origin dev", "git push --follow-tags",
                     "git commit -m 'never git push --force'"]:
            self.assertIsNone(self.says(line), line)

    def test_nothing_is_merged_into_main(self):
        self.assertEqual(self.says("git checkout main && git merge dev"), "deny")

    def test_midas_agents_have_their_own_guard(self):
        self.git("switch", "-q", "dev")
        ask = {"tool_input": {"command": "git commit -m x"}}
        self.assertEqual(self.hook("git", **ask)["hookSpecificOutput"]["permissionDecision"], "deny")
        self.assertIsNone(self.hook("git", env={"AUTOBUILD_WRITABLE": str(self.ws)}, **ask))

    # ---- start ----
    def test_start_says_where_the_work_stands(self):
        text = lambda: self.hook("start")["hookSpecificOutput"]["additionalContext"]
        self.assertIn("finished or not begun", text())
        self.commit("mine")
        self.assertEqual(text(), "Branch: feature/x.")
        self.git("switch", "-q", "dev")
        self.commit("theirs")
        self.assertIn("Nothing is built on dev", text())
        self.git("switch", "-q", "feature/x")
        self.assertIn("dev has 1 commits", text())

    def test_midas_agents_get_the_guide_once(self):
        env = {"AUTOBUILD_WRITABLE": str(self.ws)}
        text = self.hook("start", cwd=self.ws, env=env, source="startup")["hookSpecificOutput"]["additionalContext"]
        for name in set(re.findall(r"`((?:midas|rust)-[a-z-]+)`", text)):
            self.assertTrue((HOOK.parent.parent / "skills" / name / "SKILL.md").is_file(), name)
        self.assertIsNone(self.hook("start", cwd=self.ws, env=env, source="resume"))

    # ---- stop ----
    def test_stop_finds_what_this_session_broke(self):
        self.begin()
        self.assertIsNone(self.hook("stop"))
        self.page("const a=;")
        (self.repo / "try.mjs").write_text("")
        (self.repo / "ui/b.txt").write_text("<<<<<<< HEAD\n")
        why = self.hook("stop")["reason"]
        for part in ["does not parse: SyntaxError", "try.mjs", "ui/b.txt still has"]:
            self.assertIn(part, why)
        self.assertIsNone(self.hook("stop", stop_hook_active=True))

    def test_stop_finds_code_that_is_not_formatted(self):
        at = self.repo / "backend"
        (at / "src").mkdir(parents=True)
        (at / "Cargo.toml").write_text('[package]\nname = "x"\nversion = "0.1.0"\nedition = "2024"\n')
        self.begin()
        (at / "src/lib.rs").write_text("pub fn a( ) {}\n")
        self.assertIn("cargo fmt", self.hook("stop")["reason"])
        (at / "src/lib.rs").write_text("pub fn a() {}\n")
        self.assertIsNone(self.hook("stop"))

    def test_stop_leaves_earlier_work_alone(self):
        self.page("const a=;")
        old = time.time() - 60
        os.utime(self.repo / "ui/index.html", (old, old))
        self.assertIsNone(self.hook("stop"), "no known beginning")
        self.begin()
        self.assertIsNone(self.hook("stop"))

    def test_stop_in_a_midas_task(self):
        env = {"AUTOBUILD_WRITABLE": os.pathsep.join([str(self.ws), "/work"])}
        self.begin(cwd=self.ws, env=env)
        self.page("const a=;")
        self.assertEqual(self.hook("stop", cwd=self.ws, env=env)["decision"], "block")
        self.assertIsNone(self.hook("stop", cwd=self.ws, env={"AUTOBUILD_WRITABLE": "/work"}), "a reviewer changes nothing")

    # ---- the wiring ----
    def test_a_missing_or_broken_hook_blocks_nothing(self):
        hooks = json.loads(SETTINGS.read_text())["hooks"]
        lines = [h["command"] for group in hooks.values() for x in group for h in x["hooks"] if "midas.py" in h["command"]]
        self.assertEqual(len(lines), 3)
        for line in lines:
            for project, text in [(self.ws / "none", "{}"), (HOOK.parent.parent.parent, "not json")]:
                r = subprocess.run(["sh", "-c", line], input=text, capture_output=True, text=True, env=os.environ | {"CLAUDE_PROJECT_DIR": str(project)})
                self.assertEqual((r.returncode, r.stdout), (0, ""), line)


if __name__ == "__main__":
    unittest.main()
