"""Signing in as a test account, against a small fake Mimir API."""
import json, os, sys, threading, unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import accounts, envs, services

TASK = lambda i: {"id": i, "env": {"db": "db_" + i, "ws": "/nowhere"}}
ROWS = [{"email": "l@example.com", "name": "L", "role": "learner"}]


class Accounts(unittest.TestCase):
    def setUp(self):
        self.code, self.asked, self.dbs, self.up, t = 200, [], [], True, self
        class H(BaseHTTPRequestHandler):
            def log_message(self, *a): pass
            def do_POST(self):
                t.asked.append((self.path, json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
                self.send_response(t.code); self.end_headers(); self.wfile.write(b'{"access_token": "sec.ret", "detail": "Not Found"}')
        srv = HTTPServer(("127.0.0.1", 0), H); threading.Thread(target=srv.serve_forever, daemon=True).start(); self.addCleanup(srv.server_close); self.addCleanup(srv.shutdown)
        self.opened = mock.Mock()
        for m in (mock.patch.dict(envs.SLOTS, dev=(srv.server_port, 3000, 11), **{"try": (srv.server_port, 3102, 10)}), mock.patch.object(envs, "main_env", lambda: {"DATABASE_URL": "postgresql://u@localhost/maindb", "ADMIN_EMAIL": "Admin@x.com"}),
                  mock.patch.object(envs, "sql", lambda db, q: (self.dbs.append(db), json.dumps(ROWS))[1]), mock.patch.object(services, "alive", lambda f, s: self.up), mock.patch.object(services, "listening", lambda s: self.up),
                  mock.patch.object(accounts.shutil, "which", lambda x: x), mock.patch.object(accounts.subprocess, "Popen", self.opened)):
            m.start(); self.addCleanup(m.stop)

    def test_opens_the_browser_signed_in(self):
        self.assertIsNone(accounts.sign_in(TASK("A"), TASK("B"), "dev", "l@example.com")); self.assertIsNone(accounts.sign_in(TASK("A"), TASK("B"), "try", "l@example.com"))
        self.assertEqual(self.asked, [("/api/v1/auth/login", {"email": "l@example.com"})] * 2); self.assertEqual([c.args[0][1] for c in self.opened.call_args_list], [f"http://localhost:{p}/auth/callback?token=sec.ret" for p in (3000, 3102)])

    def test_reads_the_database_of_the_copy_that_runs(self):
        v = accounts.view(TASK("A"), TASK("B")); self.assertEqual((self.dbs, [p["task"] for p in v["places"]], v["form"]), (["db_A", "db_B"], ["A", "B"], "admin@x.com")); self.assertNotIn("db", v["places"][0])
        self.dbs.clear(); self.assertEqual([p["task"] for p in accounts.view(None, None)["places"]], [None]); self.assertEqual(self.dbs, ["maindb"])

    def test_refuses_anyone_not_listed_and_a_mimir_that_is_off(self):
        self.assertIn("not one of", accounts.sign_in(None, None, "dev", "real.colleague@tarento.com")); self.assertIn("not running", accounts.sign_in(None, None, "try", "l@example.com")); self.up = False
        self.assertIn("not running", accounts.sign_in(None, None, "dev", "l@example.com")); self.assertEqual(self.asked, []); self.opened.assert_not_called()

    def test_says_so_when_sign_in_by_email_is_gone(self):
        self.code = 404; self.assertIn("no longer allows", accounts.sign_in(None, None, "dev", "l@example.com")); self.code = 403; self.assertIn("refused", accounts.sign_in(None, None, "dev", "l@example.com")); self.opened.assert_not_called()


if __name__ == "__main__":
    unittest.main()
