//! The demo as a program: Midas standing in for Claude.
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

/// Starts the program in place of Claude, in that folder, and gives it one message.
fn agent(at: &Path, args: &[&str], message: &str) -> Output {
    let mut p = Command::new(env!("CARGO_BIN_EXE_midas"))
        .args(["-p", "--verbose", "--model", "claude-opus-5-6"])
        .args(args)
        .current_dir(at)
        .env("MIDAS_DEMO_SPEED", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let said = json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": message}]}});
    // outside a demo it has ended already
    let _ = writeln!(p.stdin.take().unwrap(), "{said}");
    p.wait_with_output().unwrap()
}

fn lines(out: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|x| serde_json::from_str(x).unwrap())
        .collect()
}

#[test]
fn in_a_demo_it_speaks_as_claude_does() {
    let d = tempfile::tempdir().unwrap();
    let demo = d.path().canonicalize().unwrap().join("a demo");
    let (ws, work) = (demo.join("data/features/ws"), demo.join("data/work/one"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(work.join("out")).unwrap();
    std::fs::write(demo.join(".midas-demo"), "").unwrap();
    let out = work.join("out/brainstorm.json");
    let message = format!(
        "- Feature: LRN-003 Search\nYour last action must be to write `{}` as JSON:",
        out.display()
    );
    let ran = agent(&ws, &["--session-id", "abc"], &message);
    assert!(ran.status.success(), "{ran:?}");
    let all = lines(&ran);
    assert_eq!(all[0]["subtype"], "init");
    assert_eq!(
        (&all[0]["session_id"], &all[0]["model"]),
        (&json!("abc"), &json!("claude-opus-5-6"))
    );
    assert!(all.iter().any(|x| x["type"] == "assistant"));
    assert!(all.iter().any(|x| x["type"] == "rate_limit_event"));
    assert!(all.iter().all(|x| x["written_at"].is_string()));
    let end = all.last().unwrap();
    assert_eq!(
        (&end["type"], &end["is_error"]),
        (&json!("result"), &json!(false))
    );
    let cost = end["total_cost_usd"].as_f64().unwrap();
    assert!(cost > 0.0);
    let result: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(result["status"], "done");

    // the totals of a conversation go on; those of a copy start from them, under a new id
    let again = agent(&ws, &["--resume", "abc"], "Once more");
    assert!(
        lines(&again).last().unwrap()["total_cost_usd"]
            .as_f64()
            .unwrap()
            > cost
    );
    let copy = agent(
        &ws,
        &["--resume", "abc", "--fork-session", "--tools", "Read"],
        "about feature LRN-003 Search. They read",
    );
    let copy = lines(&copy);
    assert_ne!(copy[0]["session_id"], "abc");
    assert!(copy.last().unwrap()["total_cost_usd"].as_f64().unwrap() > cost);
}

#[test]
fn outside_a_demo_it_does_nothing() {
    let d = tempfile::tempdir().unwrap();
    let ran = agent(d.path(), &["--session-id", "abc"], "Hello");
    assert_eq!(ran.status.code(), Some(1));
    assert!(ran.stdout.is_empty());
    assert!(String::from_utf8_lossy(&ran.stderr).contains("midas demo"));
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
}

/// `midas demo` from start to end: a copy of the program, a home of its own, and a `claude` that must not run.
#[cfg(unix)] // its stand-ins are shell scripts
mod whole {
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use midas::envs::http;
    use midas::util::which;
    use serde_json::{Value, json};

    /// The demo's ports are the same for every test, so one test at a time.
    static ONE: Mutex<()> = Mutex::new(());

    const PREPARING: &str = "Preparing the demo";

    fn script(file: &Path, text: &str) {
        fs::write(file, text).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn text(x: &[u8]) -> String {
        String::from_utf8_lossy(x).into_owned()
    }

    struct World {
        d: PathBuf,
        /// Where the person's settings and data are, with a space in its path.
        home: PathBuf,
        demo: PathBuf,
        _dir: tempfile::TempDir,
        _one: MutexGuard<'static, ()>,
    }

    impl World {
        fn new() -> World {
            let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path().canonicalize().unwrap();
            let (home, demo) = (d.join("a home"), d.join("the demo"));
            for x in ["a home", "only the program", "bin", "hooks", "no git"] {
                fs::create_dir_all(d.join(x)).unwrap();
            }
            fs::copy(
                env!("CARGO_BIN_EXE_midas"),
                d.join("only the program/midas"),
            )
            .unwrap();
            script(
                &d.join("bin/claude"),
                &format!(
                    "#!/bin/sh\ntouch '{}'\nexit 1\n",
                    d.join("claude-was-started").display()
                ),
            );
            // the person's own git settings: they must not reach the demo's repositories
            for hook in ["pre-commit", "commit-msg", "pre-push", "pre-merge-commit"] {
                script(&d.join("hooks").join(hook), "#!/bin/sh\nexit 1\n");
            }
            fs::write(
                d.join("gitconfig"),
                format!(
                    "[commit]\n gpgsign = true\n[push]\n gpgSign = true\n[gpg]\n program = /usr/bin/false\n[core]\n hooksPath = {}\n",
                    d.join("hooks").display()
                ),
            )
            .unwrap();
            World {
                d,
                home,
                demo,
                _dir: dir,
                _one: one,
            }
        }

        fn program(&self) -> PathBuf {
            self.d.join("only the program/midas")
        }

        fn midas(&self, args: &[&str]) -> Command {
            let git = which("git").unwrap();
            let path = format!(
                "{}:{}:/usr/bin:/bin",
                self.d.join("bin").display(),
                Path::new(&git).parent().unwrap().display()
            );
            let mut c = Command::new(self.program());
            c.args(args)
                .current_dir(&self.d)
                .env_remove("MIDAS_HOME")
                .env_remove("XDG_DATA_HOME")
                .env("HOME", &self.home)
                .env("MIDAS_DEMO", &self.demo)
                .env("MIDAS_DEMO_SPEED", "0.02")
                .env("SHELL", "/bin/sh")
                .env("PATH", path)
                .env("GIT_CONFIG_GLOBAL", self.d.join("gitconfig"))
                .env("MIDAS_URL_FILE", self.d.join("real-url"))
                .stdin(Stdio::null());
            c
        }

        fn run(&self, args: &[&str]) -> Output {
            self.midas(args).output().unwrap()
        }

        /// `midas demo --no-window`, which has to work.
        fn open(&self) -> Page {
            let out = self.run(&["demo", "--no-window"]);
            assert!(out.status.success(), "{out:?}");
            Self::page(&out)
        }

        /// The page whose address is all that was printed.
        fn page(out: &Output) -> Page {
            let said = text(&out.stdout);
            assert!(
                said.starts_with("http://localhost:") && said.lines().count() == 1,
                "{out:?}"
            );
            let page = Page::at(said.trim());
            // alerts would show on the desktop of whoever runs the tests
            page.act(json!({"action": "alerts", "on": false}));
            page
        }

        /// Waits until no Midas holds the demo's task list.
        fn closed(&self) {
            let lock = self.demo.join("data/.lock");
            until("the demo to close", || {
                fs::File::open(&lock).map_or(true, |f| f.try_lock().is_ok())
            });
        }
    }

    /// Closes what the test started, also when it fails.
    impl Drop for World {
        fn drop(&mut self) {
            for pid in pids(&self.demo) {
                // SAFETY: only sends a signal, to a service that the demo of this test started.
                unsafe { libc::killpg(pid, libc::SIGKILL) };
            }
            let url = fs::read_to_string(self.demo.join("data/midas.url")).unwrap_or_default();
            if let Some((base, token)) = url.trim().split_once('#') {
                let _ = http(Duration::from_secs(5))
                    .post(format!("{base}action"))
                    .header("X-Token", token)
                    .send(r#"{"action": "quit"}"#);
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    fn pids(demo: &Path) -> Vec<i32> {
        let Ok(all) = fs::read_dir(demo.join("data/run")) else {
            return vec![];
        };
        all.filter_map(|x| {
            let file = x.ok()?.path();
            let raw = fs::read_to_string(&file).ok()?;
            (file.extension()? == "pid").then(|| raw.lines().next()?.parse().ok())?
        })
        .filter(|pid| *pid > 1)
        .collect()
    }

    fn until(what: &str, mut ok: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !ok() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    struct Page {
        base: String,
        token: String,
    }

    impl Page {
        fn at(url: &str) -> Page {
            let (base, token) = url.split_once('#').unwrap();
            Page {
                base: base.into(),
                token: token.into(),
            }
        }

        fn try_get(&self, path: &str) -> Option<Value> {
            let mut got = http(Duration::from_secs(10))
                .get(format!("{}{path}", self.base))
                .header("X-Token", &self.token)
                .call()
                .ok()?;
            serde_json::from_str(&got.body_mut().read_to_string().ok()?).ok()
        }

        fn get(&self, path: &str) -> Value {
            self.try_get(path)
                .unwrap_or_else(|| panic!("no answer for {path}"))
        }

        /// An action that has to be possible.
        #[expect(
            clippy::needless_pass_by_value,
            reason = "json!(..) is passed straight in"
        )]
        fn act(&self, what: Value) {
            let mut got = http(Duration::from_secs(10))
                .post(format!("{}action", self.base))
                .header("X-Token", &self.token)
                .send(what.to_string())
                .unwrap();
            let said: Value =
                serde_json::from_str(&got.body_mut().read_to_string().unwrap()).unwrap();
            assert_eq!(said["error"], Value::Null, "{what}");
        }

        fn task(&self, id: &str) -> Value {
            let state = self.get("state");
            let all = state["features"].as_array().unwrap();
            all.iter().find(|x| x["id"] == id).unwrap().clone()
        }

        fn wait(&self, id: &str, status: &str) {
            until(&format!("{id} to be {status}"), || {
                self.task(id)["status"] == status
            });
        }

        /// What needs the user: the kind and the task.
        fn needs(&self) -> Vec<(String, String)> {
            let state = self.get("state");
            let all = state["needs"].as_array().unwrap();
            all.iter()
                .map(|x| {
                    let of = |k: &str| x[k].as_str().unwrap_or("").to_string();
                    (of("kind"), of("feature"))
                })
                .collect()
        }

        fn asks(&self, kind: &str, id: &str) -> bool {
            self.needs().contains(&(kind.into(), id.into()))
        }
    }

    /// Every task's status, and whether it is queued.
    fn board(page: &Page) -> BTreeMap<String, (String, bool)> {
        let state = page.get("state");
        let all = state["features"].as_array().unwrap();
        all.iter()
            .map(|x| {
                let status = x["status"].as_str().unwrap().to_string();
                (
                    x["id"].as_str().unwrap().to_string(),
                    (status, x["queued"] == true),
                )
            })
            .collect()
    }

    fn first_board(page: &Page) {
        let all = board(page);
        for (id, status) in [
            ("LRN-001", "merged"),
            ("LRN-002", "approved"),
            ("LRN-003", "built"),
            ("LRN-004", "waiting"),
            ("LRN-005", "failed"),
            ("LRN-010", "approved"),
            ("LRN-011", "waiting"),
            ("LRN-012", "building"),
            ("LRN-013", "ready"),
            ("LRN-014", "ready"),
            ("LRN-020", "paused"),
            ("LRN-021", "ready"),
            ("LRN-022", "ready"),
            ("LRN-023", "ready"),
        ] {
            assert_eq!(all[id].0, status, "{id}");
        }
        assert!(all["LRN-013"].1 && all["LRN-014"].1 && !all["LRN-021"].1);
        assert_eq!(page.task("LRN-022")["waits"], json!(["LRN-021"]));
    }

    /// Every file below a folder.
    fn files(at: &Path, into: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for x in fs::read_dir(at).unwrap() {
            let path = x.unwrap().path();
            if path.is_dir() {
                files(&path, into);
            } else {
                into.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }

    fn git(at: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(at)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        text(&out.stdout).trim().to_string()
    }

    /// The task's last commit in each repo.
    fn heads(page: &Page, id: &str) -> Value {
        let ws = PathBuf::from(page.task(id)["ws"].as_str().unwrap());
        let of = |repo: &str| git(&ws.join(repo), &["rev-parse", "HEAD"]);
        json!({"lantern-api": of("lantern-api"), "lantern-web": of("lantern-web")})
    }

    fn commit(page: &Page, id: &str) {
        let shown = page.get(&format!("changes/{id}"));
        let repos: serde_json::Map<String, Value> = shown["repos"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(repo, x)| {
                let files: Vec<&Value> = x["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| &f["file"])
                    .collect();
                let one = json!({"files": files, "message": x["message"], "print": x["print"]});
                (repo.clone(), one)
            })
            .collect();
        assert!(!repos.is_empty(), "{shown}");
        page.act(json!({"action": "commit", "feature": id, "repos": repos}));
    }

    fn resumed(page: &Page) {
        // only what this test asks for is built
        page.act(json!({"action": "auto", "on": false}));
        page.act(json!({"action": "stops", "features": ["LRN-004", "LRN-014"], "stops": []}));
        page.act(json!({"action": "resume"}));
        page.wait("LRN-012", "built");
        until("the summary of LRN-013", || page.asks("approve", "LRN-013"));
        page.act(
            json!({"action": "change", "feature": "LRN-013", "text": "Copy the quizzes too."}),
        );
        until("the new summary", || page.asks("approve", "LRN-013"));
        page.act(json!({"action": "ok", "feature": "LRN-013"}));
        page.wait("LRN-013", "built");
        page.wait("LRN-014", "built");
    }

    fn used(world: &World, page: &Page) {
        // a question
        let state = page.get("state");
        let question = state["needs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["kind"] == "question")
            .unwrap()["q"]["id"]
            .clone();
        page.act(json!({"action": "answer", "id": question, "text": "Anyone with the link"}));
        page.wait("LRN-004", "built");

        // an explanation, then a change
        page.act(json!({"action": "explain", "feature": "LRN-003", "text": "Why no filters?"}));
        until("the explanation", || {
            page.get("task/LRN-003")
                .to_string()
                .contains("first version small")
        });
        let round = page.task("LRN-003")["round"].as_u64().unwrap();
        page.act(json!({"action": "revise", "feature": "LRN-003", "text": "Show ten results."}));
        until("the change to be built", || {
            let task = page.task("LRN-003");
            task["status"] == "built" && task["round"].as_u64().unwrap() > round
        });

        // draft, commit, undo, commit, push
        let repos = page.get("changes/LRN-010");
        let files: serde_json::Map<String, Value> = repos["repos"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(repo, x)| {
                let all: Vec<&Value> = x["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| &f["file"])
                    .collect();
                (repo.clone(), json!(all))
            })
            .collect();
        page.act(json!({"action": "draft", "feature": "LRN-010", "repos": files}));
        until("the draft", || page.get("draft/LRN-010")["state"] == "done");
        commit(page, "LRN-010");
        let head = heads(page, "LRN-010")["lantern-api"].clone();
        page.act(
            json!({"action": "undo", "feature": "LRN-010", "repo": "lantern-api", "sha": head}),
        );
        commit(page, "LRN-010");
        page.act(json!({"action": "push", "feature": "LRN-010", "shas": heads(page, "LRN-010")}));
        until("the push", || page.task("LRN-010")["git"]["busy"] == false);
        assert_eq!(page.task("LRN-010")["git"]["failed"], false);
        let branch = page.task("LRN-010")["branch"].as_str().unwrap().to_string();
        let there = git(
            &world.demo.join("remotes/lantern-api.git"),
            &["rev-parse", &format!("refs/heads/{branch}")],
        );
        assert_eq!(json!(there), heads(page, "LRN-010")["lantern-api"]);
        page.act(json!({"action": "merged", "features": ["LRN-010"]}));
        page.wait("LRN-010", "merged");

        page.act(json!({"action": "add", "title": "Print <b>a list</b>", "text": "For the wall."}));
        assert_eq!(page.task("ADD-001")["title"], "Print <b>a list</b>");
    }

    fn run_services(page: &Page) {
        let states = |wanted: &str| {
            let state = page.get("state");
            let all = state["dev"]["services"].as_array().unwrap().clone();
            all.len() == 2 && all.iter().all(|x| x["state"] == wanted)
        };
        page.act(json!({"action": "services", "do": "start", "target": "all"}));
        let free = || page.get("state")["dev"]["busy"] == Value::Null;
        until("the services", || states("running") && free());
        page.act(json!({"action": "services", "do": "stop", "target": "all"}));
        until("the services to stop", || states("stopped"));

        page.act(json!({"action": "try", "feature": "LRN-003"}));
        until("the task to be started for a try", || {
            page.get("state")["try"] == "LRN-003"
        });
        let state = page.get("state");
        assert_eq!(state["starting"], Value::Null, "{state}");
        let at = format!("http://localhost:{}/", state["try_port"]);
        let mut shown = String::new();
        until("its page", || {
            let got = http(Duration::from_secs(5)).get(&at).call();
            shown = got
                .ok()
                .and_then(|mut x| x.body_mut().read_to_string().ok())
                .unwrap_or_default();
            !shown.is_empty()
        });
        assert!(shown.contains("Search across courses and notes"), "{shown}");
        page.act(json!({"action": "untry"}));
    }

    #[test]
    fn the_demo_from_start_to_end() {
        let world = World::new();
        // a real project's data and settings, and a config.json that no demo may care about
        let data = world.home.join(if cfg!(target_os = "macos") {
            "Library/Application Support/Midas"
        } else {
            ".local/share/midas"
        });
        fs::create_dir_all(data.join("projects/Mine-abc123")).unwrap();
        fs::write(data.join("projects/Mine-abc123/state.json"), "{}").unwrap();
        fs::write(data.join("config.json"), "{ not to be read").unwrap();
        let mut before = BTreeMap::new();
        files(&world.home, &mut before);

        let began = Instant::now();
        let out = world.run(&["demo", "--no-window"]);
        let took = began.elapsed();
        assert!(out.status.success(), "{out:?}");
        assert!(took < Duration::from_secs(30), "{took:?}");
        assert!(text(&out.stderr).contains(PREPARING), "{out:?}");
        let page = World::page(&out);

        first_board(&page);
        let state = page.get("state");
        assert_eq!(
            (&state["idle"], &state["project"]["demo"]),
            (&json!(true), &json!(true))
        );
        for (kind, id) in [
            ("question", "LRN-004"),
            ("approve", "LRN-011"),
            ("review", "LRN-003"),
            ("failed", "LRN-005"),
        ] {
            assert!(page.asks(kind, id), "{kind} {id}: {:?}", page.needs());
        }
        let usage = page.get("usage");
        let days: std::collections::BTreeSet<i64> = usage["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| midas::util::whole(x["at"].as_f64().unwrap() / 86400.0))
            .collect();
        assert!(days.len() >= 3, "{days:?}");
        assert!(
            page.get("log/api")["text"]
                .as_str()
                .unwrap()
                .contains("WARNING")
        );
        assert_eq!(
            page.get("accounts")["places"][0]["accounts"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert!(!page.get("health").to_string().contains("Claude Code\""));

        resumed(&page);
        used(&world, &page);
        run_services(&page);

        // Stop building starts the program again, which is the demo still
        page.act(json!({"action": "stop"}));
        let url = world.demo.join("data/midas.url");
        let mut again = None;
        until("the program to start again", || {
            let at = fs::read_to_string(&url).unwrap_or_default();
            again = at.contains('#').then(|| Page::at(at.trim()));
            again
                .as_ref()
                .and_then(|p| p.try_get("state"))
                .is_some_and(|s| s["idle"] == true)
        });
        let page = again.unwrap();
        assert_eq!(page.get("state")["project"]["demo"], true);
        page.act(json!({"action": "quit"}));
        world.closed();

        let out = world.run(&["demo", "--no-window"]);
        assert!(!text(&out.stderr).contains(PREPARING), "{out:?}");
        let page = World::page(&out);
        assert_eq!(page.task("LRN-010")["status"], "merged");
        page.act(json!({"action": "quit"}));
        world.closed();

        // the demo's folder opened by hand is the demo too
        let project = world.demo.join("project");
        let mut run = world
            .midas(&["run", "--idle", "--no-open", "--project"])
            .arg(&project)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut page = None;
        until("midas run", || {
            let at = fs::read_to_string(&url).unwrap_or_default();
            page = at.contains('#').then(|| Page::at(at.trim()));
            page.as_ref().is_some_and(|p| p.try_get("state").is_some())
        });
        let page = page.unwrap();
        assert_eq!(page.get("state")["project"]["demo"], true);
        page.act(json!({"action": "quit"}));
        assert!(run.wait().unwrap().success());

        let out = world
            .midas(&["app", "--no-window"])
            .current_dir(project.join("lantern-api"))
            .output()
            .unwrap();
        let page = World::page(&out);
        assert_eq!(page.get("state")["project"]["demo"], true);
        page.act(json!({"action": "quit"}));
        world.closed();

        assert!(!world.d.join("claude-was-started").exists());
        assert!(!world.d.join("real-url").exists());
        let mut after = BTreeMap::new();
        files(&world.home, &mut after);
        let names = |x: &BTreeMap<PathBuf, Vec<u8>>| x.keys().cloned().collect::<Vec<_>>();
        assert_eq!(names(&after), names(&before));
        assert!(after == before, "a file outside the demo changed");
    }

    #[test]
    fn a_real_project_and_the_demo_answer_at_the_same_time() {
        let world = World::new();
        let real = world.d.join("real");
        fs::create_dir_all(&real).unwrap();
        git(&real, &["init", "-q"]);
        fs::write(real.join("midas.json"), r#"{"base": "origin/main"}"#).unwrap();
        let url = world.d.join("real-url");
        let mut run = world
            .midas(&["run", "--idle", "--no-open", "--project"])
            .arg(&real)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut mine = None;
        until("the real project's page", || {
            let at = fs::read_to_string(&url).unwrap_or_default();
            mine = at.contains('#').then(|| Page::at(at.trim()));
            mine.as_ref().is_some_and(|p| p.try_get("state").is_some())
        });
        let mine = mine.unwrap();
        let demo = world.open();
        assert_ne!(mine.base, demo.base);
        assert_eq!(mine.get("state")["project"].get("demo"), None);
        assert_eq!(demo.get("state")["project"]["demo"], true);
        mine.act(json!({"action": "quit"}));
        assert!(run.wait().unwrap().success());
    }

    #[test]
    fn starting_over_gives_the_first_state_again() {
        let world = World::new();
        // two at once: one prepares, the other waits for it
        let both: Vec<_> = (0..2)
            .map(|_| {
                world
                    .midas(&["demo", "--no-window"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let both: Vec<Output> = both
            .into_iter()
            .map(|p| p.wait_with_output().unwrap())
            .collect();
        let prepared = both
            .iter()
            .filter(|x| text(&x.stderr).contains(PREPARING))
            .count();
        assert_eq!(prepared, 1, "{both:?}");
        let pages: Vec<Page> = both.iter().map(World::page).collect();
        assert_eq!(pages[0].base, pages[1].base);
        let page = &pages[0];
        page.act(json!({"action": "approve", "features": ["LRN-003"]}));

        let refused = world.run(&["demo", "--fresh", "--no-window"]);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(
            text(&refused.stderr).contains("Close Midas completely"),
            "{refused:?}"
        );
        assert_eq!(page.task("LRN-003")["status"], "approved");
        page.act(json!({"action": "quit"}));
        world.closed();

        let out = world.run(&["demo", "--fresh", "--no-window"]);
        assert!(out.status.success(), "{out:?}");
        let page = World::page(&out);
        first_board(&page);
        page.act(json!({"action": "quit"}));
        world.closed();

        // a preparation that never finished
        fs::remove_file(world.demo.join(".ready")).unwrap();
        fs::write(world.demo.join("left over"), "").unwrap();
        let half = world.run(
            &["run", "--project"]
                .into_iter()
                .chain([world.demo.join("project").to_str().unwrap()])
                .collect::<Vec<_>>(),
        );
        assert!(text(&half.stderr).contains("not finished"), "{half:?}");
        let out = world.run(&["demo", "--no-window"]);
        assert!(text(&out.stderr).contains(PREPARING), "{out:?}");
        first_board(&World::page(&out));
        assert!(!world.demo.join("left over").exists());
    }

    #[test]
    fn a_folder_that_holds_something_else_is_left_alone() {
        let world = World::new();
        fs::create_dir_all(&world.demo).unwrap();
        fs::write(world.demo.join("notes.txt"), "mine").unwrap();
        let out = world.run(&["demo", "--fresh", "--no-window"]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            text(&out.stderr).contains("holds something else"),
            "{out:?}"
        );
        let mut all = BTreeMap::new();
        files(&world.demo, &mut all);
        assert_eq!(
            all,
            BTreeMap::from([(world.demo.join("notes.txt"), b"mine".to_vec())])
        );
    }

    #[test]
    fn without_git_nothing_is_made() {
        let world = World::new();
        let out = world
            .midas(&["demo", "--no-window"])
            .env("PATH", world.d.join("no git"))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(text(&out.stderr).starts_with("git: "), "{out:?}");
        assert!(!world.demo.exists());
    }
}
