#!/usr/bin/env python3
"""Hooks for work on Midas. `.claude/settings.json` calls it with one word: start, git or stop.

These run in people's own Claude sessions and in Midas's build agents (AUTOBUILD_WRITABLE is set there).
A hook that breaks must never hold up work: every error ends in silence and exit code 0.
Test: python3 -m unittest discover -s .claude/hooks
"""
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PROTECTED = ("dev", "main")
MARKS = Path(tempfile.gettempdir()) / "midas-hooks"


def run(cwd, *args, timeout=25):
    return subprocess.run(args, cwd=cwd, capture_output=True, text=True, errors="replace", timeout=timeout)


def git(cwd, *args):
    """What git prints, or None if it fails."""
    r = run(cwd, "git", *args)
    return r.stdout.rstrip("\n") if r.returncode == 0 else None


def repos(cwd):
    """The repository of this folder. A task's folder in Midas is not one itself but holds some."""
    top = git(cwd, "rev-parse", "--show-toplevel")
    if top:
        return [Path(top)]
    return sorted(x.parent for x in Path(cwd).glob("*/.git"))


def marker(d):
    name = re.sub(r"[^\w-]", "", str(d.get("session_id", "")))
    return MARKS / name if name else None


# ---- start: remember when the session began, and say where it stands ----
def start(d):
    at = marker(d)
    if at and not at.exists():
        MARKS.mkdir(exist_ok=True)
        for old in MARKS.iterdir():
            if old.stat().st_mtime < time.time() - 14 * 86400:
                old.unlink(missing_ok=True)
        at.touch()
    if d.get("source") == "resume":
        return None
    here = repos(d["cwd"])
    if "AUTOBUILD_WRITABLE" in os.environ:
        # Claude Code does not load CLAUDE.md for Midas's agents: they start above the repository
        text = Path(__file__).with_name("task-guide.md").read_text()
    else:
        text = standing(here[0]) if len(here) == 1 else None
    return {"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}} if text else None


def standing(repo):
    branch = git(repo, "branch", "--show-current")
    if not branch or git(repo, "rev-parse", "-q", "--verify", "dev") is None:
        return None
    say = [f"Branch: {branch}."]
    new = "Make a new one from dev before the first change (CLAUDE.md, Branches)."
    if branch in PROTECTED:
        say.append(f"Nothing is built on {branch} directly. {new}")
    else:
        behind, ahead = git(repo, "rev-list", "--left-right", "--count", "dev...HEAD").split()
        if ahead == "0":
            say.append(f"It has no commit that dev does not have, so its work is finished or not begun. If this is new work: {new}")
        elif behind != "0":
            say.append(f"dev has {behind} commits that it does not have. Merge dev in before the first change.")
    changed = len((git(repo, "status", "--porcelain") or "").splitlines())
    if changed:
        say.append(f"{changed} uncommitted files were there before this session: leave them alone unless they are yours.")
    return " ".join(say)


# ---- git: the branch rules of CLAUDE.md ----
def commands(line):
    """The simple commands in a shell line, as lists of words. Text in quotes stays one word, here-documents are left out."""
    line = re.sub(r"<<-?\s*(['\"]?)(\w+)\1([^\n]*)\n.*?^\s*\2\s*$", r"\3", line, flags=re.S | re.M)
    line = line.replace("\\\n", " ").replace("\n", " ; ")
    words = shlex.shlex(line, posix=True, punctuation_chars=";&|()")
    words.whitespace_split, words.commenters = True, ""
    one = []
    for w in words:
        if w and set(w) <= set(";&|()"):
            yield one
            one = []
        else:
            one.append(w)
    yield one


def judge(line, cwd):
    """(deny or ask, why) for a git command that breaks a branch rule, or None."""
    at, moved = Path(cwd), {}
    for words in commands(line):
        while words and re.match(r"^\w+=", words[0]):
            words = words[1:]
        if len(words) == 2 and words[0] == "cd":
            at = at / os.path.expanduser(words[1])
        if not words or words[0] != "git":
            continue
        rest, where = words[1:], at
        while rest and rest[0].startswith("-"):
            if rest[0] == "-C" and len(rest) > 1:
                where = where / os.path.expanduser(rest[1])
            rest = rest[2 if rest[0] in ("-C", "-c") else 1:]
        if not rest or not where.is_dir():
            continue
        verb, args = rest[0], rest[1:]
        plain = [x for x in args if not x.startswith("-")]
        key = os.path.realpath(where)
        branch = moved.get(key) or git(where, "branch", "--show-current")
        if verb in ("switch", "checkout") and "--" not in args and plain:
            makes = next((args[i + 1] for i, x in enumerate(args[:-1]) if x in ("-b", "-B", "-c", "-C")), None)
            to = makes or plain[0]
            if makes or git(where, "rev-parse", "-q", "--verify", f"refs/heads/{to}"):
                moved[key] = to
        elif verb == "commit" and branch in PROTECTED and git(where, "rev-parse", "-q", "--verify", "MERGE_HEAD") is None:
            return "deny", f"This would commit on {branch}. Work goes on a branch of its own, made from dev: git switch -c feature/<short-name>"
        elif verb == "merge" and branch == "main" and plain:
            return "deny", "Work is merged into dev only, never into main (CLAUDE.md, Branches)."
        elif verb == "push":
            if any(re.match(r"^(--force|-[a-zA-Z]*f)", x) for x in args) or any(x.startswith("+") for x in plain[1:]):
                return "deny", "Midas's branches are never pushed with force. If the server refuses, fetch and merge origin/dev."
            targets = [x.split(":")[-1].removeprefix("refs/heads/") for x in plain[1:]] or [branch]
            if "main" in [branch if x == "HEAD" else x for x in targets]:
                return "ask", "This pushes to main. Finished work normally goes to dev."
    return None


def guard(d):
    if "AUTOBUILD_WRITABLE" in os.environ:
        return None  # Midas's own guard is stricter
    found = judge(d["tool_input"]["command"], d["cwd"])
    if not found:
        return None
    return {"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": found[0], "permissionDecisionReason": found[1]}}


# ---- stop: quick checks on what this session changed ----
def stop(d):
    at = marker(d)
    if d.get("stop_hook_active") or not at or not at.exists():
        return None
    since, own = at.stat().st_mtime, os.environ.get("AUTOBUILD_WRITABLE")
    found = []
    for repo in repos(d["cwd"]):
        if own and not any(repo.resolve().is_relative_to(Path(x).resolve()) for x in own.split(os.pathsep) if x):
            continue  # a reviewer cannot change the code
        found += faults(repo, since)
    if not found:
        return None
    return {"decision": "block", "reason": "Before you finish, mend this:\n- " + "\n- ".join(found)
            + "\nThis is asked once. If something is right as it is, leave it and say why. A result file you already wrote stays valid; write it again only if it is no longer true."}


def faults(repo, since):
    """What is wrong with the files changed since then."""
    changed = {}
    entries = iter((git(repo, "status", "--porcelain", "-z", "-uall") or "").split("\0"))
    for x in entries:
        if x[:1] in ("R", "C"):
            next(entries, None)  # the old name
        file = repo / x[3:]
        if x and file.is_file() and file.stat().st_mtime >= since:
            changed[x[3:]] = x[:2]
    out = []
    for name in changed:
        file = repo / name
        if file.stat().st_size < 2_000_000 and re.search(rb"^(<{7}|>{7}) ", file.read_bytes(), re.M):
            out.append(f"{name} still has the marks of a merge conflict.")
    for crate in ("backend", "desktop"):
        if any(x.startswith(crate + "/") and x.endswith(".rs") for x in changed) and shutil.which("cargo"):
            if run(repo / crate, "cargo", "fmt", "--check").returncode == 1:
                out.append(f"The Rust code in {crate}/ is not formatted: run `cargo fmt` there.")
    if "ui/index.html" in changed and shutil.which("node"):
        wrong = script_error((repo / "ui/index.html").read_text())
        if wrong:
            out.append(f"The script in ui/index.html does not parse: {wrong}")
    stray = [x for x, kind in changed.items() if kind == "??" and "/" not in x and x != ".DS_Store"]
    if stray:
        out.append(f"New files at the top of the repository: {', '.join(stray)}. Remove what was only for trying things out.")
    return out


def script_error(page):
    scripts = re.findall(r"<script>(.*?)</script>", page, re.S)
    if not scripts:
        return "there is no <script> left."
    for text in scripts:
        r = subprocess.run(["node", "--check", "--input-type=module", "-"], input=text, capture_output=True, text=True, timeout=15)
        if r.returncode:
            return next((x for x in r.stderr.splitlines() if "Error" in x), "node cannot read it.")
    return None


def main():
    try:
        out = {"start": start, "git": guard, "stop": stop}[sys.argv[1]](json.load(sys.stdin))
        if out:
            print(json.dumps(out))
    except Exception as e:  # see the top: never in the way
        if os.environ.get("MIDAS_HOOK_DEBUG"):
            raise
        print(f"midas hook: {e}", file=sys.stderr)


if __name__ == "__main__":
    main()
