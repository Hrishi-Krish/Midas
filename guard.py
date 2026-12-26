#!/usr/bin/env python3
"""PreToolUse hook for autobuild agents: keep edits inside the feature's folders and block
commands that change git history, the user's running services or databases."""
import json, os, re, sys

d = json.load(sys.stdin)
i = d.get("tool_input") or {}
ok = [os.path.realpath(p) for p in os.environ["AUTOBUILD_WRITABLE"].split(":")]


def deny(why):
    print("Blocked by autobuild: " + why, file=sys.stderr)
    sys.exit(2)


path = i.get("file_path") or i.get("notebook_path")
if d.get("tool_name") in ("Edit", "Write", "MultiEdit", "NotebookEdit") and path:
    real = os.path.realpath(os.path.join(d.get("cwd") or ".", path))
    if not any(real == p or real.startswith(p + os.sep) for p in ok):
        deny(f"{real} is outside this feature's folders ({', '.join(ok)}).")
    if re.search(r"/(CLAUDE|AGENTS)\.md$|/\.ai-rules\.lock$|/\.gitignore$|/\.claude/", real):
        deny(f"{real} is a protected file.")

if d.get("tool_name") == "Bash":
    c = i.get("command", "")
    if re.search(r"\bgit\b[^|;&\n]*\s(add|commit|push|stash|checkout|switch|reset|rebase|merge|pull|cherry-pick|restore|clean|worktree|branch\s+-\w*[dDmM])\b", c):
        deny("git state changes are done by the runner only. Leave changes uncommitted.")
    if re.search(r"(^|[;&|(\s])(sudo|pkill|killall|dropdb|createdb|shutdown|reboot)\s", c) or re.search(r"(?i)\b(drop|create)\s+database\b", c):
        deny("system, service and database administration is done by the runner only.")
    if re.search(r"mimir\.sh\b", c) or re.search(r"(?i)\bflushall\b", c):
        deny("the user's own running services are off limits.")
sys.exit(0)
