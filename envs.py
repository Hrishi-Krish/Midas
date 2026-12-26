"""Per-feature environment: git worktrees, copied dependencies, cloned database, test services.
Nothing here changes the main checkouts, the dev database or services it did not start."""
import json, os, re, shutil, signal, subprocess, time, urllib.parse, urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

_cfg = json.loads((Path(__file__).resolve().parent / "config.json").read_text())
ROOT = Path(_cfg["mimir"]).expanduser().resolve()  # the project Midas works on
DATA = Path(_cfg["data"]).expanduser().resolve()   # the task list, the report and each task's folder
FEATURES = DATA / "features"
if not (ROOT / "mimir-backend").is_dir():
    raise SystemExit(f'There is no Mimir in {ROOT}. Set "mimir" in config.json to its folder.')
DATA.mkdir(parents=True, exist_ok=True)
REPOS = ("mimir-backend", "mimir-frontend")
BASE_REF = "origin/development"
BASE_DB = "mimir_auto_base"
# slot: (api port, web port, redis db). "test" is for the agents, "try" is for the user,
# "dev" is for the user's own services (mimir.sh) when they are switched to a feature.
SLOTS = {"test": (8101, 3100, 9), "try": (8102, 3102, 10), "dev": (8001, 3000, 11)}
# Test builds must not reach HR, LMS, email or untracked paid voice services.
BLANK = """KRONOS_USERNAME KRONOS_PASSWORD MOODLE_XAPI_TOKEN MOODLE_BASE_URL MOODLE_PUSH_WS_TOKEN
PACKAGE_API_BASE_URL AZURE_CLIENT_ID AZURE_TENANT_ID AZURE_CLIENT_SECRET GRAPH_SENDER_UPN SMTP_HOST SMTP_USER
SMTP_PASSWORD ELEVENLABS_API_KEY GEMINI_LIVE_API_KEY SARVAM_API_KEY""".split()


RUNNING = set()  # checks in progress, so that Stop and Skip can end them


class EnvError(Exception):
    pass


def sh(cmd, cwd=None, env=None, check=True, timeout=1800):
    r = subprocess.run([str(c) for c in cmd], cwd=cwd, env={**os.environ, **(env or {})}, text=True,
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
    if check and r.returncode:
        raise EnvError(f"{' '.join(map(str, cmd))[:160]} failed:\n{r.stdout[-1500:]}")
    return r.stdout if check else r


def git(repo, *a, check=True):
    return sh(["git", "-C", repo, *a], check=check)


def main_env():
    out = {}
    for line in (ROOT / "mimir-backend/.env").read_text().splitlines():
        m = re.match(r"([A-Z_0-9]+)=(.*)", line.strip())
        if m:
            out[m[1]] = m[2].strip().strip("\"'")
    return out


def db_url(name):
    u = urllib.parse.urlsplit(main_env()["DATABASE_URL"])
    if u.hostname not in ("localhost", "127.0.0.1"):
        raise EnvError("The dev database is not on this machine; refusing to clone it.")
    return urllib.parse.urlunsplit(u._replace(path="/" + name))


def pg():
    u = urllib.parse.urlsplit(main_env()["DATABASE_URL"])
    return {"PGHOST": u.hostname, "PGPORT": str(u.port or 5432), "PGUSER": urllib.parse.unquote(u.username or ""),
            "PGPASSWORD": urllib.parse.unquote(u.password or "")}


def sql(db, q):
    return sh(["psql", "-X", "-At", "-v", "ON_ERROR_STOP=1", "-d", db, "-c", q], env=pg()).strip()


def db_exists(name):
    return sql("postgres", f"select 1 from pg_database where datname='{name}'") == "1"


def alembic(backend, db, *args, check=True):
    return sh([backend / ".venv/bin/python", "-m", "alembic", *args], cwd=backend, env={"DATABASE_URL": db_url(db)}, check=check)


def ensure_base(backend):
    """One clean copy of the dev database at the development branch's schema; features clone from it."""
    if db_exists(BASE_DB):
        return
    tmp = BASE_DB + "_tmp"
    if db_exists(tmp):  # left by an interrupted run of this function
        sh(["dropdb", tmp], env=pg())
    sh(["createdb", tmp], env=pg())
    dump = FEATURES / "base.dump"
    src = urllib.parse.urlsplit(main_env()["DATABASE_URL"]).path.lstrip("/")
    try:
        dump.touch(mode=0o600)
        sh(["pg_dump", "-Fc", "--no-owner", "-f", dump, src], env=pg())
        sh(["pg_restore", "--no-owner", "--exit-on-error", "-d", tmp, dump], env=pg())
    finally:
        dump.unlink(missing_ok=True)
    r = alembic(backend, tmp, "upgrade", "head", check=False)
    if r.returncode:
        if "Can't locate revision" not in r.stdout:
            raise EnvError("Could not migrate the copied database:\n" + r.stdout[-1500:])
        # The dev DB is on a feature branch's schema. Step the copy back, using that branch's migration files,
        # to the newest revision that development also has.
        main = ROOT / "mimir-backend"
        known = set(re.findall(r"(?:->|<base> ->) (\w+)", alembic(backend, tmp, "history")))
        mine = re.findall(r"-> (\w+)", alembic(main, tmp, "history", "-r", ":current"))
        shared = next((x for x in mine if x in known), None)
        if not shared:
            raise EnvError("The dev database's schema shares no revision with development. Is mimir-backend on the branch that migrated it?")
        alembic(main, tmp, "downgrade", shared)
        alembic(backend, tmp, "upgrade", "head")
    sql("postgres", f'alter database "{tmp}" rename to "{BASE_DB}"')


def overrides(ws, db, slot):
    api, web, rdb = SLOTS[slot]
    r = urllib.parse.urlsplit(main_env().get("REDIS_URL", "redis://localhost:6379/0"))
    o = {k: "" for k in BLANK}
    o.update(DATABASE_URL=db_url(db), REDIS_URL=urllib.parse.urlunsplit(r._replace(path=f"/{rdb}")),
             FRONTEND_URL=f"http://localhost:{web}", LOCAL_STORAGE_PUBLIC_URL=f"http://localhost:{api}",
             LOCAL_STORAGE_DIR="local_storage", STORAGE_BACKEND="local", EMAIL_SEND_ENABLED="False",
             EMAIL_PROVIDER="smtp", HR_API_BASE_URL="http://127.0.0.1:9", APP_ENV="development")
    return o


def create(fid, slug, base=None):
    """Create (or finish creating) the feature's workspace. Returns a dict stored in the runner's state."""
    ws, branch, db = FEATURES / fid, f"feat/{slug}", "mimir_auto_" + fid.lower().replace("-", "_")
    ws.mkdir(parents=True, exist_ok=True)
    bases = {}
    for repo in REPOS:
        src, dst = ROOT / repo, ws / repo
        if not dst.exists():
            git(src, "fetch", "origin", "development", check=False)  # offline is fine: use the last fetch
            git(src, "worktree", "add", "--no-track", "-b", branch, dst, base or BASE_REF)
        bases[repo] = git(dst, "rev-parse", "HEAD").strip()
    if not (ws / ".claude").exists():
        (ws / ".claude").symlink_to(ROOT / ".claude")
    be, fe = ws / REPOS[0], ws / REPOS[1]
    for src, dst in ((ROOT / REPOS[0] / ".venv", be / ".venv"), (ROOT / REPOS[1] / "node_modules", fe / "node_modules")):
        if not dst.exists():
            part = dst.with_name(dst.name + ".part")
            shutil.rmtree(part, ignore_errors=True)
            sh(["cp", "-a", src, part])
            shutil.rmtree(part / ".vite", ignore_errors=True)
            for x in (part / "bin").glob("*") if dst.name == ".venv" else ():
                # Scripts and activate carry the original's path; left alone, `.venv/bin/pip` would change the user's own.
                if x.is_file() and not x.is_symlink() and str(src).encode() in (data := x.read_bytes()):
                    x.write_bytes(data.replace(str(src).encode(), str(dst).encode()))
            part.rename(dst)
    player = ROOT / REPOS[0] / "remotion_player/node_modules"
    if player.exists() and not (be / "remotion_player/node_modules").exists():
        # A real folder of links, so the repo's "node_modules/" ignore rule covers it.
        (be / "remotion_player/node_modules").mkdir()
        for x in player.iterdir():
            (be / "remotion_player/node_modules" / x.name).symlink_to(x)
    vals = {**main_env(), **overrides(ws, db, "test")}
    envf = be / ".env"
    envf.touch(mode=0o600)
    envf.write_text("".join(f"{k}='{v}'\n" if v and "'" not in v else f"{k}={v}\n" for k, v in vals.items()))
    (fe / ".env.local").write_text(f"VITE_API_URL=http://localhost:{SLOTS['test'][0]}/api/v1\n")
    ensure_base(be)
    if not db_exists(db):
        sh(["createdb", "-T", BASE_DB, db], env=pg())
    alembic(be, db, "upgrade", "head")
    return {"ws": str(ws), "branch": branch, "db": db, "bases": bases, "start": dict(bases)}


def start(env, repo):
    """The commit the task's branch began at. `bases` is where it stands now; both move apart once something is committed."""
    return (env.get("start") or env["bases"])[repo]


def adopt(env):
    """The user may have committed in an editor or terminal while no agent was working. Go on from there."""
    for repo in REPOS:
        d = Path(env["ws"]) / repo
        if d.exists() and git(d, "branch", "--show-current").strip() == env["branch"]:
            env.setdefault("start", dict(env["bases"]))
            env["bases"][repo] = git(d, "rev-parse", "HEAD").strip()


def assert_untouched(env):
    """Agents must not have moved the branch or committed."""
    for repo in REPOS:
        d = Path(env["ws"]) / repo
        if git(d, "branch", "--show-current").strip() != env["branch"] or git(d, "rev-parse", "HEAD").strip() != env["bases"][repo]:
            raise EnvError(f"{repo} is no longer on {env['branch']} at its starting commit.")


def changed(env, whole=False):
    """{repo: files} not committed yet, or with `whole` everything the task changed since it began."""
    out = {}
    for repo in REPOS:
        d = Path(env["ws"]) / repo
        lines = (git(d, "--no-optional-locks", "-c", "core.quotepath=off", "diff", "--name-only", start(env, repo) if whole else "HEAD") + git(d, "-c", "core.quotepath=off", "ls-files", "--others", "--exclude-standard")).split("\n")
        out[repo] = sorted({x for x in lines if x and "node_modules" not in x})
    return out


def discard(env):
    """Remove a workspace that has no changes in it. Never removes one that does."""
    if any(changed(env).values()):
        return False
    assert_untouched(env)
    if any(env["bases"][r] != start(env, r) for r in REPOS):  # committed work, perhaps nowhere else
        return False
    ws = Path(env["ws"])
    for repo in REPOS:
        git(ROOT / repo, "worktree", "remove", "--force", ws / repo)
        git(ROOT / repo, "branch", "-D", env["branch"])
    if db_exists(env["db"]):
        sh(["dropdb", env["db"]], env=pg())
    shutil.rmtree(ws, ignore_errors=True)
    return True


def slim(env):
    """After a merge, drop the copied dependencies to save about 1 GB. Code and database stay."""
    for d in (REPOS[0] + "/.venv", REPOS[1] + "/node_modules"):
        shutil.rmtree(Path(env["ws"]) / d, ignore_errors=True)


# Never committed: the user's standing files, and anything that looks like a secret or a leftover.
KEEP_OUT = re.compile(r"(^|/)(CLAUDE|AGENTS)\.md$|(^|/)\.gitignore$|^\.(claude|gitnexus|run)/|^graphify-out/|^logs/|(^|/)\.env(\.(?!example$)[^/]*)?$|\.(pem|key|p12|pfx|dump|sqlite3?)$|(^|/)id_(rsa|ed25519)")


def to_commit(env):
    """{repo: (files that will be committed, files left out)}"""
    return {repo: ([f for f in fs if not KEEP_OUT.search(f)], [f for f in fs if KEEP_OUT.search(f)]) for repo, fs in changed(env).items()}


def commit(env, message, only=None):
    """Commit the feature's changes on its own branch. Never pushes."""
    env.setdefault("start", dict(env["bases"]))
    for repo, (files, _) in to_commit(env).items():
        if files and only in (None, repo):
            d = Path(env["ws"]) / repo
            git(d, "add", "-A", "--", *files)
            git(d, "commit", "-m", message, "--", *files)
            env["bases"][repo] = git(d, "rev-parse", "HEAD").strip()


def web_url(repo_dir):
    """The project's web address, from its git remote."""
    u = git(repo_dir, "remote", "get-url", "origin").strip().removesuffix(".git")
    m = re.match(r"(?:ssh://)?git@([^:/]+)(?::\d+/|[:/])(.+)$", u)
    return f"https://{m[1]}/{m[2]}" if m else u if u.startswith("http") else ""


def checks(env, cancelled=lambda: False):
    """Local CI, no AI. Returns {check name: [failure lines]}; an empty dict means everything passed."""
    be, fe = (Path(env["ws"]) / r for r in REPOS)
    files, bad = changed(env, whole=True), {}

    def run(name, cmd, cwd, pick=None):
        if cancelled():
            return
        p = subprocess.Popen([str(c) for c in cmd], cwd=cwd, env={**os.environ, "CI": "1", "NO_COLOR": "1"}, text=True,
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        RUNNING.add(p)
        try:
            text = p.communicate(timeout=2400)[0]
        except subprocess.TimeoutExpired:
            kill(p)
            text = "timed out after 40 minutes"
        finally:
            RUNNING.discard(p)
        if p.returncode:
            lines = [x for x in text.splitlines() if re.match(pick, x.strip())] if pick else []
            bad[name] = lines or text.splitlines()[-40:]

    py = be / ".venv/bin/python"
    if "requirements.txt" in files[REPOS[0]]:
        run("backend: install", [py, "-m", "pip", "install", "-q", "-r", "requirements.txt"], be)
    if "package.json" in files[REPOS[1]]:
        run("frontend: install", ["npm", "install", "--no-audit", "--no-fund"], fe)
    r = alembic(be, env["db"], "upgrade", "head", check=False)
    if r.returncode:
        bad["backend: migrations"] = r.stdout.splitlines()[-25:]
    b = fe / "node_modules/.bin"
    # Independent of each other, so they run side by side.
    jobs = [("backend: ruff", ["uvx", "--offline", "ruff", "check", "app/", "--output-format", "concise"], be, r".*:\d+:\d+:"),
            # Same rule as the backend's CI: no client may be named in roleplay code.
            ("backend: client names in roleplay code", ["bash", "-c", "! grep -rniwE 'orient|orientbell|bajaj|tata' $(find app -type f -name '*roleplay*.py') "
             "app/roleplay_call_types tests/fixtures/roleplay tests/golden/roleplay --include=*.py --include=*.json 2>/dev/null"], be, None),
            ("backend: pytest", [py, "-m", "pytest", "-q", "-p", "no:cacheprovider"], be, r"(FAILED|ERROR) "),
            ("frontend: eslint", [b / "eslint", ".", "--max-warnings", "0"], fe, None),
            ("frontend: tsc", [b / "tsc", "-b"], fe, r".*error TS"),
            ("frontend: vitest", [b / "vitest", "run"], fe, r"(FAIL|×) "),
            ("frontend: build", [b / "vite", "build"], fe, None)]
    with ThreadPoolExecutor(4) as pool:
        list(pool.map(lambda j: run(*j), jobs))
    return bad


def new_failures(now, baseline):
    out = {}
    for name, lines in now.items():
        old = set(baseline.get(name, []))
        fresh = [x for x in lines if x.split(" - ")[0] not in {o.split(" - ")[0] for o in old}]
        if name not in baseline or fresh:
            out[name] = fresh or lines
    return out


class Stack:
    """API, worker and frontend for one feature. Stops only the processes it started."""

    def __init__(self, env, slot):
        self.env, self.slot, self.procs = env, slot, []
        self.api, self.web, self.rdb = SLOTS[slot]

    def start(self):
        ws = Path(self.env["ws"])
        be, fe = ws / REPOS[0], ws / REPOS[1]
        for port in (self.api, self.web):
            if subprocess.run(["bash", "-c", f"exec 3<>/dev/tcp/127.0.0.1/{port}"], stderr=subprocess.DEVNULL).returncode == 0:
                raise EnvError(f"Port {port} is already in use.")
        sh(["redis-cli", "-n", str(self.rdb), "flushdb"])  # this DB number belongs to autobuild
        e = {**os.environ, **overrides(ws, self.env["db"], self.slot), "PYTHONUNBUFFERED": "1",
             "VITE_API_URL": f"http://localhost:{self.api}/api/v1"}
        logs = ws / "logs"
        logs.mkdir(exist_ok=True)
        py = str(be / ".venv/bin/python")
        for name, cmd, cwd in (
            ("api", [py, "-m", "uvicorn", "app.main:app", "--port", str(self.api)], be),
            ("celery", [py, "-m", "celery", "-A", "app.workers.celery_app", "worker", "--loglevel=info", "--concurrency=2",
                        "-n", f"autobuild-{self.slot}@%h"], be),
            ("web", [str(fe / "node_modules/.bin/vite"), "--port", str(self.web), "--strictPort"], fe)):
            with open(logs / f"{self.slot}-{name}.log", "w") as fh:
                self.procs.append(subprocess.Popen(cmd, cwd=cwd, env=e, stdin=subprocess.DEVNULL, stdout=fh,
                                                   stderr=subprocess.STDOUT, start_new_session=True))
        for url in (f"http://localhost:{self.api}/openapi.json", f"http://localhost:{self.web}/"):
            end = time.time() + 90
            while True:
                try:
                    urllib.request.urlopen(url, timeout=5).close()
                    break
                except Exception as ex:
                    if time.time() > end or any(p.poll() is not None for p in self.procs):
                        self.stop()
                        raise EnvError(f"Test services did not start ({url}: {ex}). See {logs}")
                    time.sleep(1)
        return self

    def stop(self):
        for p in self.procs:
            kill(p)
        self.procs = []


def kill(p, grace=8):
    if p.poll() is None:
        try:
            os.killpg(p.pid, signal.SIGTERM)
            p.wait(grace)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            p.wait()
        except ProcessLookupError:
            pass


def ai_spend(env):
    """What Mimir's own AI calls have cost in this feature's database."""
    return float(sql(env["db"], "select coalesce(sum(total_cost),0) from llm_usage_logs"))
