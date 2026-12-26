"""The user's own Mimir services (Celery, API, frontend), run through mimir.sh. No AI and no network.
They run either from the user's checkouts or from one feature's workspace; `f` is that feature, or None for the checkouts."""
import os, re, socket, subprocess, time
from pathlib import Path

import envs

NAMES = {"celery": "Celery worker", "api": "Backend API", "web": "Frontend"}
PORTS = {"api": envs.SLOTS["dev"][0], "web": envs.SLOTS["dev"][1]}


def root(f):
    return Path(f["env"]["ws"]) if f else envs.ROOT


def environ(f):
    """mimir.sh takes the folder from MIMIR_ROOT. A feature also gets its own database, and no email, HR or LMS access."""
    e = {**os.environ, "MIMIR_ROOT": str(root(f))}
    return {**e, **envs.overrides(root(f), f["env"]["db"], "dev"), "VITE_API_URL": "/api/v1"} if f else e


def alive(f, svc):
    try:
        os.kill(int((root(f) / ".run" / f"{svc}.pid").read_text()), 0)
        return True
    except (OSError, ValueError):
        return False


def listening(svc):
    try:
        socket.create_connection(("localhost", PORTS[svc]), 0.3).close()
        return True
    except OSError:
        return False


def status(f):
    out = []
    for s, name in NAMES.items():
        up, port = alive(f, s), PORTS.get(s)
        heard = listening(s) if port else up
        out.append({"id": s, "name": name, "port": port, "state": ("running" if heard else "starting") if up else "taken" if port and heard else "stopped"})
    return out


def branches(f):
    """Branch of each repo, read straight from git's HEAD files."""
    out = {}
    for repo in envs.REPOS:
        g = root(f) / repo / ".git"
        try:
            if g.is_file():
                g = Path(g.read_text().split(":", 1)[1].strip())
            head = (g / "HEAD").read_text().strip()
            out[repo] = head.removeprefix("ref: refs/heads/") if head.startswith("ref:") else "detached at " + head[:8]
        except (OSError, IndexError):
            out[repo] = "unknown"
    return out


def runnable(f):
    ws = root(f)
    return (ws / envs.REPOS[0] / ".venv").exists() and (ws / envs.REPOS[1] / "node_modules").exists()


def control(f, action, which):
    """start, stop or restart some services. Returns (worked, what mimir.sh printed)."""
    text = []
    if action in ("stop", "restart"):
        for s in which:
            text.append(_mimir(f, "stop", s))
    if action in ("start", "restart"):
        for s in which:
            free = time.time() + 10  # a service that was just stopped can hold its port a moment longer
            while s in PORTS and not alive(f, s) and listening(s) and time.time() < free:
                time.sleep(0.3)
            if s in PORTS and not alive(f, s) and listening(s):
                text.append(f"Port {PORTS[s]} is in use by another program, so {NAMES[s]} was not started.")
                continue
            text.append(_mimir(f, "start", s))
        end = time.time() + 45  # wait until they answer, so that "started" means usable
        while time.time() < end and any(alive(f, s) and s in PORTS and not listening(s) for s in which):
            time.sleep(0.5)
        good = all(alive(f, s) and (s not in PORTS or listening(s)) for s in which)
    else:
        good = not any(alive(f, s) for s in which)
    return good, "\n".join(x.strip() for x in text if x.strip())


def _mimir(f, action, svc):
    r = subprocess.run(["bash", str(envs.ROOT / "mimir.sh"), action, svc], env=environ(f), stdin=subprocess.DEVNULL,
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=60)
    return r.stdout


def upgrade(f):
    be = root(f) / envs.REPOS[0]
    r = subprocess.run([str(be / ".venv/bin/python"), "-m", "alembic", "upgrade", "head"], cwd=be, env=environ(f), stdin=subprocess.DEVNULL,
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=900)
    text = r.stdout.strip()[-4000:]
    if "Can't locate revision" in text:
        text = "The database is on a migration that this branch does not have. Switch to the branch that made it, or merge that branch first.\n\n" + text
    elif "Multiple head" in text:
        text = "This branch has more than one newest migration. They must be put in one line before upgrading.\n\n" + text
    return r.returncode == 0, text or "Already at the newest migration."


def log(f, svc, lines=400):
    try:
        with open(root(f) / "logs" / f"{svc}.log", "rb") as fh:
            fh.seek(0, 2)
            fh.seek(max(0, fh.tell() - 200_000))
            text = fh.read().decode(errors="replace")
    except OSError:
        return "No log yet."
    return "\n".join(re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", text).splitlines()[-lines:])
