"""Committing and pushing a task from the page. A commit stays on this computer until the user pushes it. Nothing here merges, forces or opens a merge request."""
import os, re, subprocess, tempfile, urllib.parse
from pathlib import Path

import envs

SHOWN = 60_000  # characters of one file's changes that the page shows
QUIET = {"GIT_TERMINAL_PROMPT": "0", "GIT_EDITOR": "true", "GIT_SSH_COMMAND": "ssh -o BatchMode=yes -o ConnectTimeout=15"}


def git(env, repo, *a, extra=None, text=None, timeout=60, check=True):
    """Like envs.git, but keeps warnings out of the result. File names are taken literally: [id].tsx is no pattern."""
    r = subprocess.run(["git", "--no-optional-locks", "--literal-pathspecs", "-c", "core.quotepath=off", "-C", str(Path(env["ws"]) / repo), *map(str, a)], input=text, text=True, errors="replace",
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, stdin=None if text is not None else subprocess.DEVNULL, timeout=timeout, env={**os.environ, **QUIET, **(extra or {})})
    if check and r.returncode:
        raise envs.EnvError((r.stderr or r.stdout).strip()[-900:] or f"git {a[0]} did not work")
    return r.stdout if check else r


def head(env, repo):
    return git(env, repo, "rev-parse", "HEAD").strip()


def left(env, repo):
    """What is not committed: ({file: A, M or D}, files that are never committed)."""
    x = git(env, repo, "diff", "--name-status", "--no-renames", "-z", "HEAD").split("\0")
    files = dict(zip(x[1::2], x[0::2])) | {f: "A" for f in git(env, repo, "ls-files", "--others", "--exclude-standard", "-z").split("\0") if f}
    files = {f: st for f, st in sorted(files.items()) if "node_modules" not in f}
    return {f: st for f, st in files.items() if not envs.KEEP_OUT.search(f)}, [f for f in files if envs.KEEP_OUT.search(f)]


def commits(env, repo):
    """The task's own commits, newest first, each with whether GitLab has it."""
    span = envs.start(env, repo) + ".."
    there = set()
    for ref in (f"refs/remotes/origin/{env['branch']}", f"refs/remotes/{envs.BASE_REF}"):  # GitLab may delete the branch once it is merged
        if git(env, repo, "rev-parse", "-q", "--verify", ref, check=False).returncode == 0:
            there |= set(git(env, repo, "rev-list", span + ref).split())
    rows = [r.split("\x1f") for r in git(env, repo, "log", "-50", "--first-parent", "--format=%H%x1f%s%x1f%ct", span + "HEAD").splitlines()]
    return [{"sha": h, "subject": s, "at": int(t), "pushed": h in there} for h, s, t in rows]


def status(f):
    """Per repo: files left to commit, files left out, commits, and where to go on GitLab."""
    env, out = f["env"], {}
    for repo in envs.REPOS:
        files, never = left(env, repo)
        cs = commits(env, repo)
        out[repo] = {"left": files, "out": never, "commits": cs, "undo": cs[0]["sha"] if cs and cs[0]["sha"] in f["git"]["mine"] and not cs[0]["pushed"] else None,
                     "link": (f["git"]["links"].get(repo) or new_request(env, repo)) if any(c["pushed"] for c in cs) else "", "error": f["git"]["error"].get(repo, "")}
    return out


def tally(st):
    """The same in a few numbers, for the board and the dashboard."""
    return {"left": sum(len(r["left"]) for r in st.values()), "local": sum(not c["pushed"] for r in st.values() for c in r["commits"]), "pushed": sum(c["pushed"] for r in st.values() for c in r["commits"]),
            "links": {k: r["link"] for k, r in st.items() if r["link"]}}


def new_request(env, repo):
    """GitLab's own page for opening a merge request from the task's branch."""
    web = envs.web_url(Path(env["ws"]) / repo)
    return f"{web}/-/merge_requests/new?" + urllib.parse.urlencode({"merge_request[source_branch]": env["branch"], "merge_request[target_branch]": envs.BASE_REF.split("/", 1)[1]}) if web else ""


def split(names, numbers, patch):
    """Turn git's three listings into one row per file."""
    x, rows = names.split("\0"), []
    count = {p[2]: p[:2] for p in (n.split("\t", 2) for n in numbers.split("\0") if n)}
    parts = {}
    for p in re.split(r"^(?=diff --git )", patch, flags=re.M):
        parts.setdefault(p.split("\n", 1)[0], []).append(p)
    for st, name in zip(x[0::2], x[1::2]):
        add, gone = count.get(name, ("0", "0"))
        body = "".join(parts.get(f"diff --git a/{name} b/{name}", []))
        at = re.search(r"^@@", body, re.M)
        body = body[at.start():] if at else ""
        rows.append({"file": name, "st": st, "add": int(add) if add.isdigit() else 0, "del": int(gone) if gone.isdigit() else 0, "binary": add == "-", "patch": body[:SHOWN], "cut": len(body) > SHOWN})
    return rows


def pending(env, repo, only=None):
    """The changes as they would be committed, new files included, and a fingerprint of them. Uses an index and object store of its own, so the repo is only read."""
    files, never = left(env, repo)
    files = [f for f in files if only is None or f in only]
    with tempfile.TemporaryDirectory() as t:
        extra = {"GIT_INDEX_FILE": f"{t}/index", "GIT_OBJECT_DIRECTORY": t, "GIT_ALTERNATE_OBJECT_DIRECTORIES": git(env, repo, "rev-parse", "--path-format=absolute", "--git-path", "objects").strip()}
        git(env, repo, "read-tree", "HEAD", extra=extra)
        if files:
            git(env, repo, "add", "-A", "--", *files, extra=extra)
        d = lambda *a: git(env, repo, "diff", "--cached", "--no-renames", "--no-ext-diff", "--no-color", *a, "HEAD", extra=extra)
        return {"files": split(d("--name-status", "-z"), d("--numstat", "-z"), d()), "out": never, "print": git(env, repo, "write-tree", extra=extra).strip()}


def shown(env, repo, sha):
    """One of the task's commits."""
    if sha not in [c["sha"] for c in commits(env, repo)]:
        raise envs.EnvError("That commit is not on this task's branch.")
    d = lambda *a: git(env, repo, "diff", "--no-renames", "--no-ext-diff", "--no-color", *a, sha + "^", sha)
    return {"files": split(d("--name-status", "-z"), d("--numstat", "-z"), d()), "message": git(env, repo, "log", "-1", "--format=%B", sha).strip()}


def on_branch(env, repo):
    if git(env, repo, "branch", "--show-current").strip() != env["branch"]:
        raise envs.EnvError(f"The folder is no longer on {env['branch']}. Nothing was done.")


def commit(env, repo, files, message, seen):
    """Commit exactly these files as the user saw them. Returns the new commit."""
    on_branch(env, repo)
    now, _ = left(env, repo)
    if not files or set(files) - set(now) or pending(env, repo)["print"] != seen:
        raise envs.EnvError("The files changed since you opened this. Look at them again before you commit.")
    env.setdefault("start", dict(env["bases"]))
    if gone := [f for f in files if now[f] == "D"]:
        git(env, repo, "rm", "-q", "--cached", "--ignore-unmatch", "--", *gone)
    if kept := [f for f in files if now[f] != "D"]:
        git(env, repo, "add", "--", *kept)
    git(env, repo, "commit", "-q", "-F", "-", "--only", "--", *files, text=message.strip() + "\n")
    env["bases"][repo] = head(env, repo)
    return env["bases"][repo]


def undo(env, repo, sha, mine):
    """Take back the last commit. Its changes stay in the files. Returns its message."""
    on_branch(env, repo)
    cs = commits(env, repo)
    if not cs or cs[0]["sha"] != sha or head(env, repo) != sha:
        raise envs.EnvError("Only the last commit can be undone.")
    if cs[0]["pushed"]:
        raise envs.EnvError("This commit is already on GitLab, so it cannot be undone from here.")
    if sha not in mine:
        raise envs.EnvError("This commit was not made in Midas. Undo it where you made it.")
    message = git(env, repo, "log", "-1", "--format=%B", sha).strip()
    git(env, repo, "reset", "-q", "--mixed", sha + "~1")
    env["bases"][repo] = head(env, repo)
    return message


def push(env, repo, sha):
    """Send the branch up to `sha` to GitLab. Never forces. Returns the merge request's address if there already is one."""
    r = git(env, repo, "push", "origin", f"{sha}:refs/heads/{env['branch']}", timeout=300, check=False)
    if r.returncode:
        if re.search(r"non-fast-forward|fetch first", r.stderr):
            raise envs.EnvError("GitLab has commits on this branch that are not here, so it did not accept the push. Nothing was overwritten. Bring them in first, for example from the Terminal button.")
        raise envs.EnvError(r.stderr.strip()[-800:] or "The push did not work.")
    found = re.findall(r"https?://\S+/-/merge_requests/\d+", r.stderr)
    return found[-1] if found else ""


def digest(env, repo, files, room=50_000, each=6_000):
    """The changes as text for whoever drafts the message: every file by name, long ones cut."""
    rows = pending(env, repo, set(files))["files"]
    out = ["Files:"] + [f"{x['st']} {x['file']} +{x['add']} -{x['del']}" for x in rows] + ["", "Changes:"]
    lock = re.compile(r"(^|/)(package-lock\.json|[\w.-]+\.lock)$")
    for x in rows:
        if x["patch"] and not lock.search(x["file"]) and room > 0:
            body = x["patch"][:min(each, room)]
            room -= len(body)
            out += [f"--- {x['file']}", body + ("\n[cut]" if len(body) < len(x["patch"]) or x["cut"] else "")]
    return "\n".join(out)


def drafts(text):
    """{repo: message} from the drafter's answer."""
    parts = re.split(r"^=+ *(mimir-\w+) *=*\s*$", text, flags=re.M)
    clean = lambda m: re.sub(r"^```\w*\n|\n```$", "", m.strip()).strip()
    return {r: clean(m)[:4000] for r, m in zip(parts[1::2], parts[2::2]) if r in envs.REPOS and clean(m)}
