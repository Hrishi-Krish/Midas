"""What only Mimir needs: a database copy per task, its services, and signing in for testing.
Midas runs these from project.json and says in MIDAS_... which copy it means. Nothing here changes the dev database."""
import json, os, re, subprocess, sys, urllib.error, urllib.parse, urllib.request
from pathlib import Path

ROOT, WS = Path(os.environ["MIDAS_ROOT"]), Path(os.environ["MIDAS_WS"])
TASK, SLOT = os.environ.get("MIDAS_TASK", ""), os.environ.get("MIDAS_SLOT", "test")
API, WEB = os.environ.get("MIDAS_PORT_API", ""), os.environ.get("MIDAS_PORT_WEB", "")
BE, FE = WS / "mimir-backend", WS / "mimir-frontend"
REDIS = {"test": 9, "try": 10, "dev": 11}  # these database numbers belong to Midas
BASE_DB = "mimir_auto_base"
# Test builds must not reach HR, LMS, email or untracked paid voice services.
BLANK = """KRONOS_USERNAME KRONOS_PASSWORD MOODLE_XAPI_TOKEN MOODLE_BASE_URL MOODLE_PUSH_WS_TOKEN
PACKAGE_API_BASE_URL AZURE_CLIENT_ID AZURE_TENANT_ID AZURE_CLIENT_SECRET GRAPH_SENDER_UPN SMTP_HOST SMTP_USER
SMTP_PASSWORD ELEVENLABS_API_KEY GEMINI_LIVE_API_KEY SARVAM_API_KEY""".split()



class EnvError(Exception):
    pass


def sh(cmd, cwd=None, env=None, check=True, timeout=1800):
    r = subprocess.run([str(c) for c in cmd], cwd=cwd, env={**os.environ, **(env or {})}, text=True,
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
    if check and r.returncode:
        raise EnvError(f"{' '.join(map(str, cmd))[:160]} failed:\n{r.stdout[-1500:]}")
    return r.stdout if check else r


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
    dump = WS / "base.dump"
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


def main_db():
    return urllib.parse.urlsplit(main_env()["DATABASE_URL"]).path.lstrip("/")


def db():
    """The database of the copy that Midas means."""
    return "mimir_auto_" + TASK.lower().replace("-", "_") if TASK else main_db()


def overrides():
    r = urllib.parse.urlsplit(main_env().get("REDIS_URL", "redis://localhost:6379/0"))
    o = {k: "" for k in BLANK}
    o.update(DATABASE_URL=db_url(db()), REDIS_URL=urllib.parse.urlunsplit(r._replace(path=f"/{REDIS[SLOT]}")),
             FRONTEND_URL=f"http://localhost:{WEB}", LOCAL_STORAGE_PUBLIC_URL=f"http://localhost:{API}",
             LOCAL_STORAGE_DIR="local_storage", STORAGE_BACKEND="local", EMAIL_SEND_ENABLED="False",
             EMAIL_PROVIDER="smtp", HR_API_BASE_URL="http://127.0.0.1:9", APP_ENV="development")
    return o


def prepare():
    player, links = ROOT / "mimir-backend/remotion_player/node_modules", BE / "remotion_player/node_modules"
    if player.exists() and not links.exists():
        links.mkdir(parents=True)  # a real folder of links, so the repo's "node_modules/" ignore rule covers it
        for x in player.iterdir():
            (links / x.name).symlink_to(x)
    vals = {**main_env(), **overrides()}
    envf = BE / ".env"
    envf.touch(mode=0o600)
    envf.write_text("".join(f"{k}='{v}'\n" if v and "'" not in v else f"{k}={v}\n" for k, v in vals.items()))
    (FE / ".env.local").write_text(f"VITE_API_URL=http://localhost:{API}/api/v1\n")
    ensure_base(BE)
    if not db_exists(db()):
        sh(["createdb", "-T", BASE_DB, db()], env=pg())
    alembic(BE, db(), "upgrade", "head")


def remove():
    if TASK and db_exists(db()):
        sh(["dropdb", db()], env=pg())


def migrate():
    print(alembic(BE, db(), "upgrade", "head"))


def flush():
    sh(["redis-cli", "-n", str(REDIS[SLOT]), "flushdb"])


def run(name):
    """Becomes the service, so that Midas can end it."""
    py = str(BE / ".venv/bin/python")
    cmd, at = {
        "api": ([py, "-m", "uvicorn", "app.main:app", "--port", API], BE),
        "celery": ([py, "-m", "celery", "-A", "app.workers.celery_app", "worker", "--loglevel=info", "--concurrency=2", "-n", f"autobuild-{SLOT}@%h"], BE),
        "web": ([str(FE / "node_modules/.bin/vite"), "--port", WEB, "--strictPort"], FE)}[name]
    os.environ.update({**overrides(), "PYTHONUNBUFFERED": "1", "VITE_API_URL": f"http://localhost:{API}/api/v1"})
    os.chdir(at)
    os.execv(cmd[0], cmd)


def own(action, name):
    """The user's own services go through mimir.sh, so its menu in the terminal and Midas agree."""
    e = {"MIMIR_ROOT": str(WS), **({**overrides(), "VITE_API_URL": "/api/v1"} if TASK else {})}
    print(sh(["bash", ROOT / "mimir.sh", action, name], env=e, check=False).stdout)


def upgrade():
    r = alembic(BE, db(), "upgrade", "head", check=False)
    if "Can't locate revision" in r.stdout:
        print("The database is on a migration that this branch does not have. Switch to the branch that made it, or merge that branch first.\n")
    if "Multiple head" in r.stdout:
        print("This branch has more than one newest migration. They must be put in one line before upgrading.\n")
    print(r.stdout or "Already at the newest migration.")
    sys.exit(r.returncode)


def spent():
    print(float(sql(db(), "select coalesce(sum(total_cost),0) from llm_usage_logs")))


# Only made-up addresses and the built-in admins. The databases also hold real colleagues, who must never be listed or signed in as.
TEST = r"""is_active and (email ~ '^[^@]+@([a-z0-9-]+\.)*(example\.(com|org|net)|[a-z0-9-]+\.(local|test))$' or role = 'hr_admin' and email like 'admin@%')"""


def listed():
    return json.loads(sql(db(), f"select coalesce(json_agg(json_build_object('email', email, 'name', full_name, 'role', role) order by role, email like 'rpt%', full_name, email), '[]') from users where {TEST}"))


def accounts():
    form = main_env().get("ADMIN_EMAIL", "").lower()
    note = "Accounts of real colleagues are never listed here."
    if form:
        note = f'The form behind "Sign in with email & password" takes only {form}. ' + note
    print(json.dumps({"accounts": listed(), "note": note}))


def sign_in():
    """Uses the backend's sign-in by email, which has no password. That route is to be removed at release; this stops working then."""
    email = os.environ["MIDAS_EMAIL"]
    if email not in [a["email"] for a in listed()]:
        raise EnvError("That is not one of the test accounts.")
    req = urllib.request.Request(f"http://localhost:{API}/api/v1/auth/login", json.dumps({"email": email}).encode(), {"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=15) as r:
            token = json.load(r)["access_token"]
    except urllib.error.HTTPError as e:
        gone = e.code in (404, 405) and "recognised" not in e.read().decode("utf-8", "replace")
        raise EnvError("This version of Mimir no longer allows sign-in by email alone." if gone else f"Mimir refused this account (error {e.code}).")
    except (OSError, ValueError, KeyError):
        raise EnvError("The Mimir API did not answer. Its log is in Services.")
    print(f"http://localhost:{WEB}/auth/callback?" + urllib.parse.urlencode({"token": token}))


if __name__ == "__main__":
    what, *rest = sys.argv[1:]
    try:
        {"prepare": prepare, "remove": remove, "migrate": migrate, "flush": flush, "run": run, "own": own, "upgrade": upgrade,
         "spent": spent, "accounts": accounts, "sign-in": sign_in}[what](*rest)
    except (EnvError, OSError, subprocess.TimeoutExpired) as e:
        sys.exit(str(e))
