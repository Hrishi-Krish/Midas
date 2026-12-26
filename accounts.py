"""Sign in to a running Mimir as a test account. Microsoft sign-in fails in a task's copy, and the login form takes only the one admin,
so this uses the backend's sign-in by email (POST /auth/login), which has no password. That route is to be removed at release; this stops working then."""
import json, shutil, subprocess, urllib.error, urllib.parse, urllib.request

import envs, services

# Only made-up addresses and the built-in admins. The databases also hold real colleagues, who must never be listed or signed in as.
TEST = r"""is_active and (email ~ '^[^@]+@([a-z0-9-]+\.)*(example\.(com|org|net)|[a-z0-9-]+\.(local|test))$' or role = 'hr_admin' and email like 'admin@%')"""


def places(active, trying):
    """The copies of Mimir that Midas runs: the user's services, and a task opened with Try it. Each with its own database."""
    main = urllib.parse.urlsplit(envs.main_env()["DATABASE_URL"]).path.lstrip("/")
    up = all(services.alive(active, s) and services.listening(s) for s in services.PORTS)
    out = [{"id": "dev", "task": active and active["id"], "db": active["env"]["db"] if active else main, "up": up}]
    if trying:
        out.append({"id": "try", "task": trying["id"], "db": trying["env"]["db"], "up": True})
    return out


def listed(db):
    rows = envs.sql(db, f"select coalesce(json_agg(json_build_object('email', email, 'name', full_name, 'role', role) order by role, email like 'rpt%', full_name, email), '[]') from users where {TEST}")
    return json.loads(rows)


def view(active, trying):
    out = []
    for p in places(active, trying):
        try:
            p["accounts"] = listed(p["db"])
        except (envs.EnvError, OSError, ValueError, subprocess.TimeoutExpired):
            p["accounts"], p["error"] = [], "The accounts could not be read. Check that PostgreSQL is running."
        out.append({k: v for k, v in p.items() if k != "db"})
    return {"places": out, "form": envs.main_env().get("ADMIN_EMAIL", "").lower()}


def sign_in(active, trying, where, email):
    """Opens the browser signed in. Returns what went wrong, or None. The session token is never logged or returned."""
    p = next((p for p in places(active, trying) if p["id"] == where), None)
    if not p or not p["up"]:
        return "Mimir is not running there. Start the API and the frontend in Services first."
    if email not in [a["email"] for a in listed(p["db"])]:
        return "That is not one of the test accounts."
    if not shutil.which("xdg-open"):
        return "xdg-open is not available on this computer."
    api, web, _ = envs.SLOTS[where]
    req = urllib.request.Request(f"http://localhost:{api}/api/v1/auth/login", json.dumps({"email": email}).encode(), {"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=15) as r:
            token = json.load(r)["access_token"]
    except urllib.error.HTTPError as e:
        return "This version of Mimir no longer allows sign-in by email alone." if e.code in (404, 405) and "recognised" not in e.read().decode("utf-8", "replace") else f"Mimir refused this account (error {e.code})."
    except (OSError, ValueError, KeyError):
        return "The Mimir API did not answer. Its log is in Services."
    subprocess.Popen(["xdg-open", f"http://localhost:{web}/auth/callback?" + urllib.parse.urlencode({"token": token})], stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
