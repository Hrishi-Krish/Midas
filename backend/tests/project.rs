//! A project that Midas knows nothing about: one git repository, from its copy to its services.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::collections::BTreeSet;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use common::{act, script, until};
use midas::config::{Config, Ctx, TEST, TRY};
use midas::envs::{Services, StartError};
use midas::runner::Runner;
use midas::state::{Env, Feature};
use midas::workspace::{Real, Workspace};
use midas::{envs, services};

fn git(d: &Path, args: &[&str]) {
    let who = ["-c", "user.name=T", "-c", "user.email=t@example.com"];
    let ok = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(who)
        .args(args)
        .output()
        .unwrap();
    assert!(ok.status.success(), "{args:?}: {ok:?}");
}

/// A port that is free for the user's own copy, and with the shifts of `TEST` and `TRY` for the others.
/// No two tests get the same ones: these run at once, and one test's `TRY` could be the `TEST` of another.
/// They are below those that the system gives to any program that asks.
fn ports() -> u16 {
    static GIVEN: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
    // another run of these tests, in another folder, most likely begins elsewhere
    let first = 20_000 + u16::try_from(std::process::id() % 40).unwrap() * 300;
    let free = |p: u16| !envs::answers(p) && TcpListener::bind(("127.0.0.1", p)).is_ok();
    let mut given = midas::process::hold(&GIVEN);
    let port = (first..first + 300 - TRY.shift)
        .find(|p| {
            [0, TEST.shift, TRY.shift]
                .into_iter()
                .map(|x| p + x)
                .all(|x| !given.contains(&x) && free(x))
        })
        .unwrap();
    given.extend([port, port + TEST.shift, port + TRY.shift]);
    port
}

fn project(d: &Path, file: Option<&Value>) -> PathBuf {
    let root = d.join("my shop"); // a space, as in many real folders
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "trunk"]);
    fs::write(root.join("page.html"), "hello").unwrap();
    fs::write(root.join(".gitignore"), "deps/\nmade\n").unwrap();
    fs::create_dir(root.join("deps")).unwrap();
    fs::write(root.join("deps/x"), "x").unwrap();
    if let Some(v) = file {
        fs::write(root.join("midas.json"), v.to_string()).unwrap();
    }
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "first"]);
    root
}

fn open(d: &Path, root: &Path) -> Arc<Ctx> {
    Arc::new(load(d, root))
}

fn load(d: &Path, root: &Path) -> Ctx {
    let mut cfg: Config = serde_json::from_str(include_str!("../default-config.json")).unwrap();
    cfg.project = Some(root.display().to_string());
    cfg.data = Some(d.join("data").display().to_string());
    // an empty home: the program must bring what it needs
    Ctx::new(&d.join("nowhere"), cfg).unwrap()
}

fn shop(port: u16) -> Value {
    json!({"name": "Shop", "repos": [{"key": "shop", "path": ".", "id": "SHOP", "name": "Shop", "copy": ["deps", "none"], "checks": [
            {"name": "page", "run": "grep -q hello page.html"},
            {"name": "deps", "run": "test -f deps/x && echo 'bad: no' && exit 1", "pick": "^bad"},
            {"name": "seldom", "run": "exit 1", "when": "other.txt"}]}],
        "env": {"WHERE": "{slot}-{task}"},
        "prepare": ["echo \"$WHERE\" > shop/made"], "remove": ["echo \"{task}\" > \"{root}/removed\""],
        "services": [{"id": "web", "name": "Web", "repo": "shop", "port": port, "ready": "/page.html",
            "run": "python3 -m http.server {port:web} --bind 127.0.0.1"}],
        "spent": "echo 0.25"})
}

#[test]
fn a_task_gets_its_own_copy_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let root = project(&d, Some(&shop(ports())));
    let (ctx, ws) = {
        let c = open(&d, &root);
        (c.clone(), Real::new(c))
    };
    let env = ws.create("ADD-001", "add-001-x", None).unwrap();
    let copy = env.repo("shop");
    assert!(!Path::new(&env.ws).join(".aside").exists());
    assert_eq!(env.target("shop"), "trunk");
    assert_eq!(fs::read_to_string(copy.join("deps/x")).unwrap(), "x");
    assert_eq!(
        fs::read_to_string(copy.join("made")).unwrap(),
        "test-ADD-001\n"
    );
    let bad = ws.checks(&env, &|| false).unwrap();
    assert_eq!(json!(bad), json!({"shop: deps": ["bad: no"]}));
    assert!((ws.ai_spend(&env).unwrap() - 0.25).abs() < 1e-9);
    ws.ready(&env).unwrap();
    let stack = envs::Stack::start(&ctx, &env, TEST).unwrap();
    let at = stack.places()[0].1.clone();
    let text = envs::http(Duration::from_secs(5))
        .get(format!("{at}/page.html"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert_eq!(text, "hello");
    stack.stop();
    assert!(!envs::answers(stack.front().unwrap()));
    // work is never thrown away
    fs::write(copy.join("page.html"), "changed").unwrap();
    assert!(!ws.discard(&env).unwrap());
    fs::write(copy.join("page.html"), "hello").unwrap();
    assert!(ws.discard(&env).unwrap());
    assert!(!copy.exists() && fs::read_to_string(root.join("removed")).unwrap() == "ADD-001\n");
    assert_eq!(fs::read_to_string(root.join("page.html")).unwrap(), "hello");
}

#[test]
fn a_service_that_ends_is_named_with_its_last_lines() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let mut file = shop(ports());
    file["services"][0]["run"] = json!("printf '\\033[31mboom\\033[0m\\n'; exit 3");
    let ctx = open(&d, &project(&d, Some(&file)));
    let env = Real::new(ctx.clone())
        .create("ADD-001", "add-001-x", None)
        .unwrap();
    let why = envs::Stack::start(&ctx, &env, TEST)
        .unwrap_err()
        .to_string();
    let first = why.lines().next().unwrap_or_default();
    assert!(
        first.contains("Web ended by itself") && first.contains('3'),
        "{why}"
    );
    assert!(why.contains("boom") && !why.contains('\x1b'), "{why}");
}

#[test]
fn a_taken_port_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let ctx = open(&d, &project(&d, Some(&shop(ports()))));
    let env = Real::new(ctx.clone())
        .create("ADD-001", "add-001-x", None)
        .unwrap();
    let port = ctx.project.services[0].port_in(TEST).unwrap();
    let _other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let why = envs::Stack::start(&ctx, &env, TEST)
        .unwrap_err()
        .to_string();
    assert_eq!(why, format!("Port {port} is already in use."));
}

#[test]
fn the_users_own_services_start_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let port = ports();
    let ctx = open(&d, &project(&d, Some(&shop(port))));
    let state = || services::status(&ctx, None)[0]["state"].clone();
    let all = ["web".to_string()];
    assert_eq!(state(), "stopped");
    let (good, said) = services::control(&ctx, None, "start", &all).unwrap();
    assert!(good && state() == "running", "{said}");
    assert_eq!(services::branches(&ctx, None), json!({"shop": "trunk"}));
    let (good, said) = services::control(&ctx, None, "stop", &all).unwrap();
    assert!(good && state() == "stopped", "{said}");
    // another program on the port is left alone
    let _other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    assert_eq!(state(), "taken");
}

/// A project whose services are these, and a free port for those that want one.
fn served(d: &Path, services: impl FnOnce(u16) -> Value) -> (PathBuf, u16) {
    let port = ports();
    let mut file = shop(port);
    file["services"] = services(port);
    (project(d, Some(&file)), port)
}

fn web(run: &str, port: Option<u16>) -> Value {
    json!({"id": "web", "name": "Web", "repo": "shop", "port": port, "run": run})
}

fn all(ids: &[&str]) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

/// The state of the first service, and whether it ended by itself.
fn seen(ctx: &Ctx) -> (String, bool) {
    let s = &services::status(ctx, None)[0];
    (
        s["state"].as_str().unwrap().into(),
        s["ended"].as_bool().unwrap(),
    )
}

fn waits(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// End a service from outside, as a crash would.
fn kill(file: &Path) {
    let raw = fs::read_to_string(file).unwrap();
    let group = format!("-{}", raw.lines().next().unwrap());
    let done = Command::new("kill")
        .args(["-9", "--", &group])
        .status()
        .unwrap();
    assert!(done.success());
}

#[test]
fn a_start_that_fails_says_why() {
    for port in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let run = "echo 'no database'; exit 1";
        let (root, _) = served(&d, |p| json!([web(run, port.then_some(p))]));
        let ctx = open(&d, &root);
        assert_eq!(seen(&ctx), ("stopped".into(), false), "never started");
        let (good, said) = services::control(&ctx, None, "start", &all(&["web"])).unwrap();
        assert!(!good, "{said}");
        assert_eq!(
            said,
            "Web ended right after it was started. The last lines of its log:\nno database"
        );
        assert_eq!(seen(&ctx), ("stopped".into(), true));
        services::control(&ctx, None, "stop", &all(&["web"])).unwrap();
        assert_eq!(seen(&ctx), ("stopped".into(), false));
    }
}

#[test]
fn a_service_that_ends_later_is_told_apart_from_a_stopped_one() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (root, port) = served(&d, |_| json!([web("exec sleep 30", None)]));
    let ctx = open(&d, &root);
    let asked = Instant::now();
    let (good, said) = services::control(&ctx, None, "start", &all(&["web"])).unwrap();
    assert!(good && asked.elapsed() >= Duration::from_secs(2), "{said}");
    assert_eq!(said, "Web started.");
    assert_eq!(seen(&ctx), ("running".into(), false));
    let file = d.join("data/run/own-web.pid");
    kill(&file);
    waits("it ended", || seen(&ctx) == ("stopped".into(), true));
    assert_eq!(seen(&open(&d, &root)), ("stopped".into(), true), "reopened");
    // a file from before the computer was last started
    let old = fs::File::options().append(true).open(&file).unwrap();
    old.set_modified(SystemTime::UNIX_EPOCH).unwrap();
    assert_eq!(seen(&ctx), ("stopped".into(), false));
    // another program on the port of a service that had crashed
    old.set_modified(SystemTime::now()).unwrap();
    let mut with_port = shop(port);
    with_port["services"] = json!([web("exec sleep 30", Some(port))]);
    fs::write(root.join("midas.json"), with_port.to_string()).unwrap();
    let ctx = open(&d, &root);
    assert_eq!(seen(&ctx), ("stopped".into(), true));
    let _other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    assert_eq!(seen(&ctx), ("taken".into(), false));
}

/// Stop on another thread, while the state is read all along.
fn stops_quietly(ctx: &Ctx) {
    std::thread::scope(|scope| {
        let stop = scope.spawn(|| services::control(ctx, None, "stop", &all(&["web"])).unwrap());
        while !stop.is_finished() {
            assert!(!seen(ctx).1, "a stop is not an end by itself");
            std::thread::sleep(Duration::from_millis(10));
        }
        let (good, said) = stop.join().unwrap();
        assert!(good, "{said}");
    });
    assert_eq!(seen(ctx), ("stopped".into(), false));
}

#[test]
fn a_stop_is_never_seen_as_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (root, _) = served(&d, |_| json!([web("exec sleep 30", None)]));
    let ctx = open(&d, &root);
    services::control(&ctx, None, "start", &all(&["web"])).unwrap();
    stops_quietly(&ctx);
}

#[test]
fn a_projects_own_commands_and_process_file_work_too() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (root, _) = served(&d, |_| {
        // its stop command leaves the file behind, and returns a while after the process ended
        json!([{"id": "web", "name": "Web", "repo": "shop",
            "start": "sleep 30 > web.log 2>&1 & echo $! > web.pid",
            "stop": "kill $(cat web.pid); sleep 1", "pid": "web.pid", "log": "web.log"}])
    });
    let ctx = open(&d, &root);
    let file = root.join("web.pid");
    let start = || services::control(&ctx, None, "start", &all(&["web"])).unwrap();
    let (good, said) = start();
    assert!(good && said == "Web started.", "{said}");
    let raw = fs::read_to_string(&file).unwrap();
    let done = Command::new("kill").arg(raw.trim()).status().unwrap();
    assert!(done.success());
    waits("it ended", || seen(&ctx) == ("stopped".into(), true));
    services::control(&ctx, None, "stop", &all(&["web"])).unwrap();
    assert!(!file.exists() && seen(&ctx) == ("stopped".into(), false));
    assert!(start().0);
    stops_quietly(&ctx);
    assert!(!file.exists());
}

#[test]
fn each_service_that_failed_is_named_with_its_lines() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (root, _) = served(&d, |_| {
        let one = |id: &str, name: &str, run: &str| json!({"id": id, "name": name, "repo": "shop", "run": run});
        json!([
            one("web", "Web", "exec sleep 30"),
            one("db", "Database", "echo '<b>x</b>'; exit 1"),
            one("quiet", "Quiet", "exit 0"),
            one("long", "Long", "i=1; while [ $i -le 30 ]; do echo line $i.; i=$((i+1)); done; exit 1"),
            one("wide", "Wide", "printf 'x%.0s' $(seq 5000); exit 1"),
            {"id": "own", "name": "Own", "repo": "shop", "start": "echo 'no such file'; exit 1"}])
    });
    let ctx = open(&d, &root);
    let ids = all(&["web", "db", "quiet", "long", "wide", "own"]);
    let (good, said) = services::control(&ctx, None, "start", &ids).unwrap();
    services::control(&ctx, None, "stop", &all(&["web"])).unwrap();
    assert!(!good, "{said}");
    for part in [
        "Web started.\n",
        "Database ended right after it was started. The last lines of its log:\n<b>x</b>\n",
        "Quiet ended right after it was started. It printed nothing.\n",
        "no such file\nOwn did not start.",
    ] {
        assert!(said.contains(part), "{part:?} in {said}");
    }
    assert!(
        said.contains("line 11.\n") && said.contains("line 30.") && !said.contains("line 10."),
        "{said}"
    );
    assert_eq!(
        said.matches('x').count() - "<b>x</b>".matches('x').count(),
        1500
    );
}

#[test]
fn a_log_shows_its_last_2000_lines() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let mut file = shop(ports());
    file["services"][0]["log"] = json!("web.log");
    let root = project(&d, Some(&file));
    let ctx = open(&d, &root);
    let log = || services::log(&ctx, None, "web");
    assert_eq!(log(), "No log yet.");
    let written: Vec<String> = (1..=2_500).map(|n| format!("line {n}")).collect();
    fs::write(root.join("web.log"), written.join("\n")).unwrap();
    let text = log();
    let shown: Vec<&str> = text.lines().collect();
    assert_eq!(
        (shown.len(), shown.first(), shown.last()),
        (2_000, Some(&"line 501"), Some(&"line 2500"))
    );
}

#[test]
fn a_project_without_a_file_works_too() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let ctx = open(&d, &project(&d, None));
    let ws = Real::new(ctx.clone());
    let r = Runner::new(ctx.clone(), ws, true).unwrap();
    let v = r.view();
    assert_eq!(
        v["project"]["repos"],
        json!([{"key": "my-shop", "id": "SHOP", "name": "My shop"}])
    );
    assert_eq!(
        (&v["project"]["accounts"], &v["project"]["open"]),
        (&json!(false), &Value::Null)
    );
    // every instruction can be filled in without Midas's own folder
    let mut f = Feature::new("ADD-001", "T", "", "a line", &[]);
    f.env = Some(Env {
        ws: "/w".into(),
        branch: "b".into(),
        from: indexmap::IndexMap::default(),
        bases: indexmap::IndexMap::default(),
        start: None,
    });
    r.lock().s.features.insert("ADD-001".into(), f);
    let more: Vec<(&str, String)> = [
        "out", "fields", "lane", "repo", "note", "budget", "ai", "places", "known", "question",
        "about", "recent", "changes", "checks",
    ]
    .map(|k| (k, format!("<{k}>")))
    .into();
    for name in [
        "rules", "spec", "plan", "build", "test", "triage", "explain", "commit",
    ] {
        let text = r.fill(name, "ADD-001", &more).unwrap();
        assert!(
            text.len() > 200 && !text.to_lowercase().contains("mimir"),
            "{name}"
        );
    }
    assert!(ctx.browser().is_file() && ctx.page().contains("<html"));
}

#[test]
fn a_builder_is_told_which_checks_follow() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let mut file = shop(ports());
    file["repos"][0]["checks"] = json!([
        {"name": "page", "run": "grep -q hello page.html"},
        {"name": "braces", "run": "test {a} = '{{b}}'", "when": "other.txt"}]);
    let ctx = open(&d, &project(&d, Some(&file)));
    let r = Runner::new(ctx.clone(), Real::new(ctx), true).unwrap();
    let f = Feature::new("ADD-001", "T", "", "a line", &[]);
    r.lock().s.features.insert("ADD-001".into(), f);
    let none = "The program runs no checks on this repo for this task, so run the project's own tests yourself.";
    let told = r.checks_after("ADD-001", "shop");
    assert!(
        told.ends_with("\n- page: `grep -q hello page.html`\n- braces: `test {a} = '{{b}}'` (only if other.txt changed)"),
        "{told}"
    );
    assert_eq!(r.checks_after("ADD-001", "other"), none);
    let more = ["out", "fields", "lane", "repo"].map(|k| (k, String::new()));
    let mut more = more.to_vec();
    more.push(("checks", told));
    let prompt = r.fill("build", "ADD-001", &more).unwrap();
    assert!(prompt.contains("`test {a} = '{{b}}'`"), "{prompt}");
    r.lock().s.features["ADD-001"].skips = vec!["checks".into()];
    assert_eq!(r.checks_after("ADD-001", "shop"), none);
    // a repo without any checks
    file["repos"][0]["checks"] = json!([]);
    let d = d.join("bare");
    fs::create_dir(&d).unwrap();
    let ctx = open(&d, &project(&d, Some(&file)));
    let r = Runner::new(ctx.clone(), Real::new(ctx), true).unwrap();
    let f = Feature::new("ADD-001", "T", "", "a line", &[]);
    r.lock().s.features.insert("ADD-001".into(), f);
    assert_eq!(r.checks_after("ADD-001", "shop"), none);
}

/// Everything is real except Claude: the copy, the checks, the services and git.
#[test]
fn a_task_is_built_from_start_to_finish() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let root = project(&d, Some(&shop(ports())));
    let mut ctx = load(&d, &root);
    ctx.tools.claude = script(
        &d.join("claude"),
        &format!(
            "#!/bin/sh\nFAKE_DIR='{}' exec '{}' \"$@\"\n",
            d.display(),
            env!("CARGO_BIN_EXE_fake-claude")
        ),
    );
    ctx.set(|c| {
        c.stops = vec![];
        c.min_free_disk_gb = 0.0;
    });
    let ctx = Arc::new(ctx);
    let put = |name: &str, v: Value| fs::write(d.join(name), v.to_string()).unwrap();
    put("lanes", json!([[{"lane": "SHOP-1", "repo": "shop"}]]));
    // the first try breaks a check, so the program has to send it back to the right agent
    put("edit-SHOP-1-1", json!({"shop/page.html": "broken"}));
    put("edit-SHOP-1-2", json!({"shop/page.html": "hello again"}));
    let r = Runner::new(ctx.clone(), Real::new(ctx.clone()), false).unwrap();
    r.lock().s.alerts = false; // no pop-ups on the computer that runs the tests
    assert_eq!(
        act(
            &r,
            json!({"action": "add", "title": "Greet twice", "text": "Say it again"})
        ),
        None
    );
    let work = r.clone();
    let run = std::thread::spawn(move || work.run());
    until(&r, "the task to be built", 60, || {
        let c = r.lock();
        c.s.features
            .get("ADD-001")
            .is_some_and(|f| f.status == "built")
            && c.current.is_none()
    });
    let names: Vec<String> = fs::read_to_string(d.join("calls.log"))
        .unwrap()
        .lines()
        .map(|x| {
            serde_json::from_str::<Value>(x).unwrap()["name"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        names,
        ["brainstorm", "planner", "SHOP-1", "SHOP-1", "tester"]
    );
    let f = r.lock().f("ADD-001").clone();
    let env = f.env.unwrap();
    assert_eq!(
        fs::read_to_string(env.repo("shop").join("page.html")).unwrap(),
        "hello again"
    );
    assert_eq!(fs::read_to_string(root.join("page.html")).unwrap(), "hello");
    assert!(!envs::answers(
        ctx.project.services[0].port_in(TEST).unwrap()
    ));
    r.shutdown();
    run.join().unwrap();
}

/// A task's copy of the shop, in a folder of its own.
fn copied(d: &Path, file: &Value) -> (PathBuf, Arc<Ctx>, Arc<Real>, Env) {
    let root = project(d, Some(file));
    let ctx = open(d, &root);
    let ws = Real::new(ctx.clone());
    let env = ws.create("ADD-001", "add-001-x", None).unwrap();
    (root, ctx, ws, env)
}

#[test]
fn removed_dependencies_come_back_and_code_stays() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (_, _, ws, env) = copied(&d, &shop(ports()));
    let copy = env.repo("shop");
    fs::write(copy.join("page.html"), "hello, changed").unwrap();
    fs::write(copy.join("new.html"), "new").unwrap();
    let status = || envs::git(&copy, &["status", "--porcelain"]).unwrap();
    let before = status();
    assert!(!ws.lacks(&env));
    ws.slim(&env);
    assert!(!copy.join("deps").exists() && !Path::new(&env.ws).join(".aside").exists());
    assert!(ws.lacks(&env));
    let why = ws.ready(&env).unwrap_err();
    assert!(why.0.contains("is missing"), "{}", why.0);
    // unfinished copies, also where an earlier version left them
    let left = [
        Path::new(&env.ws).join(".aside/deps-old"),
        copy.join("deps.part"),
    ];
    for at in &left {
        fs::create_dir_all(at).unwrap();
        fs::write(at.join("y"), "y").unwrap();
    }
    ws.restore(&env).unwrap();
    assert!(!left[1].exists() && !Path::new(&env.ws).join(".aside").exists());
    assert_eq!(fs::read_to_string(copy.join("deps/x")).unwrap(), "x");
    ws.ready(&env).unwrap();
    assert!(!ws.lacks(&env));
    assert_eq!(fs::read(copy.join("page.html")).unwrap(), b"hello, changed");
    assert_eq!(fs::read(copy.join("new.html")).unwrap(), b"new");
    assert_eq!(status(), before);
}

#[test]
fn what_is_still_there_is_not_copied_again() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (_, _, ws, env) = copied(&d, &shop(ports()));
    let x = env.repo("shop").join("deps/x");
    fs::write(&x, "installed by an agent").unwrap();
    // what a removal left when the program ended halfway
    let left = Path::new(&env.ws).join(".aside");
    fs::create_dir_all(left.join("old")).unwrap();
    fs::write(left.join("old/y"), "y").unwrap();
    ws.restore(&env).unwrap();
    assert_eq!(fs::read_to_string(x).unwrap(), "installed by an agent");
    assert!(!left.exists());
}

#[test]
fn a_failed_copy_leaves_nothing_in_the_repo() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (root, _, ws, env) = copied(&d, &shop(ports()));
    ws.slim(&env);
    let own = root.join("deps/x");
    let mode = |m: u32| fs::set_permissions(&own, fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    let unreadable = fs::read(&own).is_err();
    let done = ws.restore(&env);
    mode(0o644);
    if !unreadable {
        return; // root reads everything
    }
    let why = done.unwrap_err();
    assert!(why.0.starts_with("shop/deps: "), "{}", why.0);
    let copy = env.repo("shop");
    assert!(!copy.join("deps").exists() && !copy.join("deps.part").exists());
}

#[test]
fn git_lists_nothing_while_a_copy_is_unfinished() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let (root, _, ws, env) = copied(&d, &shop(ports()));
    let copy = env.repo("shop");
    fs::write(copy.join("page.html"), "hello, changed").unwrap();
    let listed = || {
        let status = envs::git(&copy, &["status", "--porcelain"]).unwrap();
        (status, midas::saving::left(&env, "shop").unwrap())
    };
    let before = listed();
    ws.slim(&env);
    // opening a named pipe waits for a writer, so it holds the copy up
    let pipe = root.join("deps/pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    // not in a scope, so that a failed check cannot hang the run
    let (other, same) = (ws.clone(), env.clone());
    let restoring = std::thread::spawn(move || other.restore(&same));
    let aside = Path::new(&env.ws).join(".aside");
    let unfinished = || Some(fs::read_dir(&aside).ok()?.next()?.ok()?.path());
    let end = Instant::now() + Duration::from_secs(30);
    let part = loop {
        if let Some(part) = unfinished().filter(|x| x.is_dir()) {
            break part;
        }
        assert!(Instant::now() < end, "no copy began in {}", aside.display());
        std::thread::sleep(Duration::from_millis(20));
    };
    // something to list, whatever the copy has reached
    fs::write(part.join("half"), "half").unwrap();
    let during = listed();
    let placed = copy.join("deps").exists() || copy.join("deps.part").exists();
    // Open for both, which does not wait. A pipe is no regular file, so the copy now fails.
    let writer = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe)
        .unwrap();
    let done = restoring.join().unwrap();
    drop(writer);
    assert_eq!(during, before);
    assert!(!placed, "an unfinished copy was in the repo");
    let why = done.unwrap_err();
    assert!(why.0.starts_with("shop/deps: "), "{}", why.0);
    assert!(!aside.exists());
    fs::remove_file(&pipe).unwrap();
    ws.restore(&env).unwrap();
    assert_eq!(fs::read_to_string(copy.join("deps/x")).unwrap(), "x");
    assert_eq!(listed(), before);
}

#[test]
fn a_reopened_task_can_be_tried_and_switched_to() {
    const F: &str = "ADD-001";
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    // a service without a port, so that it cannot meet the servers of the other tests
    let mut file = shop(ports());
    file["services"] =
        json!([{"id": "web", "name": "Web", "repo": "shop", "run": "exec sleep 30"}]);
    let (_, ctx, ws, env) = copied(&d, &file);
    let deps = env.repo("shop").join("deps");
    let r = Runner::new(ctx, ws, true).unwrap();
    {
        let mut c = r.lock();
        c.s.alerts = false; // no pop-ups on the computer that runs the tests
        let mut f = Feature::new(F, "T", "", "a line", &[]);
        (f.status, f.before, f.env) = ("approved".into(), Some("built".into()), Some(env));
        c.s.features.insert(F.into(), f);
        c.s.order.push(F.into());
    }
    let on = |kind: &str| act(&r, json!({"action": kind, "feature": F}));
    let runnable = || {
        let v = r.view();
        let all = v["features"].as_array().unwrap();
        all.iter().find(|f| f["id"] == F).unwrap()["runnable"] == true
    };
    assert_eq!(on("merged"), None);
    until(&r, "the removal", 30, || !deps.exists());
    assert!(!runnable());
    let why = on("switch");
    common::says(why, "were removed after it was merged");
    assert_eq!((on("reopen"), on("reopen")), (None, None));
    assert_eq!(r.lock().f(F).status, "built");
    assert!(runnable() && !deps.exists());
    assert_eq!(on("try"), None);
    until(&r, "the services", 60, || r.view()["try"] == F);
    assert_eq!(fs::read_to_string(deps.join("x")).unwrap(), "x");
    assert_eq!(on("untry"), None);
    assert_eq!((on("approve"), on("merged")), (None, None));
    until(&r, "the second removal", 30, || !deps.exists());
    assert_eq!((on("reopen"), on("switch")), (None, None));
    until(&r, "the switch", 30, || r.view()["dev"]["busy"].is_null());
    let dev = r.view()["dev"].clone();
    assert_eq!(
        (&dev["last"]["ok"], &dev["active"]),
        (&json!(true), &json!(F)),
        "{dev}"
    );
    assert_eq!(fs::read_to_string(deps.join("x")).unwrap(), "x");
    r.shutdown();
}

/// A copy of a project described by `file`, ready to have its services started.
fn copy(d: &Path, file: &Value) -> (Arc<Ctx>, midas::state::Env, PathBuf) {
    let root = project(d, Some(file));
    let ctx = open(d, &root);
    let env = Real::new(ctx.clone())
        .create("ADD-001", "add-001-x", None)
        .unwrap();
    (ctx, env, root)
}

#[test]
fn every_taken_port_is_reported_in_the_projects_order() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let api = ports();
    let web = std::iter::repeat_with(ports).find(|p| *p != api).unwrap();
    let mut file = shop(api);
    file["services"][0]["name"] = json!("Api");
    let mut second = file["services"][0].clone();
    (second["id"], second["name"], second["port"]) = (json!("front"), json!("Web"), json!(web));
    file["services"].as_array_mut().unwrap().push(second);
    let (ctx, env, _) = copy(&d, &file);
    let _a = TcpListener::bind(("127.0.0.1", api + 100)).unwrap();
    let _b = TcpListener::bind(("127.0.0.1", web + 100)).unwrap();
    let got = envs::Stack::start(&ctx, &env, TEST);
    assert!(
        matches!(&got, Err(StartError::Taken(x))
            if *x == [("Api".to_string(), api + 100), ("Web".to_string(), web + 100)]),
        "{got:?}"
    );
}

#[test]
fn a_service_that_ends_by_itself_is_not_a_taken_port() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let mut file = shop(ports());
    file["services"][0]["run"] = json!("exit 1");
    let (ctx, env, _) = copy(&d, &file);
    let got = envs::Stack::start(&ctx, &env, TEST);
    assert!(matches!(got, Err(StartError::Failed(_))), "{got:?}");
}

#[test]
fn a_port_let_go_in_a_moment_does_not_stop_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let port = ports();
    let (ctx, env, _) = copy(&d, &shop(port));
    let other = TcpListener::bind(("127.0.0.1", port + 100)).unwrap();
    let gone = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        drop(other);
    });
    let stack = envs::Stack::start(&ctx, &env, TEST).unwrap();
    stack.stop();
    gone.join().unwrap();
}

#[test]
fn a_port_taken_during_the_start_is_a_taken_port() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let port = ports();
    let mut file = shop(port);
    file["services"][0]["run"] = json!(r#"touch "{root}/begun"; sleep 1; exit 1"#);
    let (ctx, env, root) = copy(&d, &file);
    let (done, ended) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        while !root.join("begun").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _held = TcpListener::bind(("127.0.0.1", port + 100)).unwrap();
        let _ = ended.recv(); // until the start has returned
    });
    let got = envs::Stack::start(&ctx, &env, TEST);
    drop(done);
    other.join().unwrap();
    assert!(matches!(got, Err(StartError::Taken(_))), "{got:?}");
}

/// A folder marked as a cache, as the tools that build into it do.
fn cache(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let tag = "Signature: 8a477f597d28d172789f06886806bc55\n";
    fs::write(dir.join("CACHEDIR.TAG"), tag).unwrap();
    fs::write(dir.join("built"), "built").unwrap();
}

fn put(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

#[test]
fn a_merge_frees_the_build_caches_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let root = project(&d, Some(&shop(ports())));
    let rules = "deps/\nmade\ntarget/\njunk/\na b*/\ncode/\npart/*\n!part/keep\n\
                 bad/\nshort/\nlinktag/\nvenv/\nnested/\nlink\n";
    fs::write(root.join(".gitignore"), rules).unwrap();
    put(&root.join("code/tracked"), "code");
    git(&root, &["add", ".gitignore"]);
    git(&root, &["add", "-f", "code/tracked"]);
    git(&root, &["commit", "-q", "-m", "rules"]);
    let ws = Real::new(open(&d, &root));
    let env = ws.create("ADD-001", "add-001-x", None).unwrap();
    let copy = env.repo("shop");

    let gone = ["backend/target", "junk/inner", "a b*[c]"];
    for x in gone {
        cache(&copy.join(x));
    }
    let outside = d.join("outside");
    cache(&outside);
    cache(&root.join("backend/target"));
    for x in ["code", "part", "plain", "venv", "nested"] {
        cache(&copy.join(x));
    }
    git(&copy.join("nested"), &["init", "-q"]);
    let tag = fs::read_to_string(outside.join("CACHEDIR.TAG")).unwrap();
    put(&copy.join("bad/CACHEDIR.TAG"), &tag.replace('8', "9"));
    put(&copy.join("short/CACHEDIR.TAG"), "Signature: 8a477f");
    fs::create_dir(copy.join("linktag")).unwrap();
    midas::os::link(
        &outside.join("CACHEDIR.TAG"),
        &copy.join("linktag/CACHEDIR.TAG"),
    )
    .unwrap();
    midas::os::link(&outside, &copy.join("link")).unwrap();
    for (file, text) in [
        ("page.html", "changed"),
        ("new.txt", "new"),
        ("junk/file", "junk"),
        ("code/other", "other"),
        ("part/keep", "keep"),
        ("venv/pyvenv.cfg", "home = x"),
    ] {
        put(&copy.join(file), text);
    }
    let kept: Vec<(PathBuf, Vec<u8>)> = [
        "page.html",
        "new.txt",
        "made",
        "junk/file",
        "code/tracked",
        "code/other",
        "code/built",
        "part/keep",
        "part/built",
        "plain/built",
        "bad/CACHEDIR.TAG",
        "short/CACHEDIR.TAG",
        "linktag/CACHEDIR.TAG",
        "venv/built",
        "nested/built",
        "link/built",
    ]
    .iter()
    .map(|x| copy.join(x))
    .chain([outside.join("built"), root.join("backend/target/built")])
    .map(|at| {
        let data = fs::read(&at).unwrap();
        (at, data)
    })
    .collect();
    let state = || {
        [
            &["branch", "--show-current"][..],
            &["rev-parse", "HEAD"],
            &["status", "--porcelain"],
        ]
        .map(|x| common::git(&copy, x))
    };
    let before = state();

    ws.slim(&env);

    for x in gone {
        assert!(!copy.join(x).exists(), "{x} is still there");
    }
    assert!(!copy.join("deps").exists());
    for (at, data) in kept {
        assert_eq!(fs::read(&at).ok(), Some(data), "{}", at.display());
    }
    assert!(
        fs::symlink_metadata(copy.join("link"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(state(), before);
}

#[test]
fn a_cache_with_tracked_files_stays_under_another_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let root = project(&d, Some(&shop(ports())));
    fs::write(root.join(".gitignore"), "deps/\nmade\ncache/\n").unwrap();
    put(&root.join("Cache/code"), "code");
    git(&root, &["add", ".gitignore"]);
    git(&root, &["add", "-f", "Cache/code"]);
    git(&root, &["commit", "-q", "-m", "code"]);
    let ws = Real::new(open(&d, &root));
    let env = ws.create("ADD-001", "add-001-x", None).unwrap();
    let copy = env.repo("shop");
    // in two steps, as a Mac takes the two names for one
    fs::rename(copy.join("Cache"), copy.join("x")).unwrap();
    fs::rename(copy.join("x"), copy.join("cache")).unwrap();
    cache(&copy.join("cache"));
    ws.slim(&env);
    assert_eq!(fs::read_to_string(copy.join("cache/code")).unwrap(), "code");
}

#[test]
fn every_repo_of_a_task_is_cleaned() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let repos = ["web", "api", "docs"];
    let listed = repos.map(|x| json!({"key": x, "path": x, "id": x.to_uppercase(), "name": x}));
    let root = project(&d, Some(&json!({"name": "Shop", "repos": listed})));
    let own = |at: &Path| {
        fs::create_dir_all(at).unwrap();
        git(at, &["init", "-q", "-b", "trunk"]);
        fs::write(at.join(".gitignore"), "target/\n").unwrap();
        git(at, &["add", "-A"]);
        git(at, &["commit", "-q", "-m", "first"]);
    };
    for x in repos {
        own(&root.join(x));
    }
    let ws = Real::new(open(&d, &root));
    let env = ws.create("ADD-001", "add-001-x", None).unwrap();
    for x in ["web", "api"] {
        cache(&env.repo(x).join("target"));
    }
    let outside = d.join("outside");
    own(&outside);
    cache(&outside.join("target"));
    fs::rename(env.repo("docs"), d.join("moved")).unwrap();
    midas::os::link(&outside, &env.repo("docs")).unwrap();

    ws.slim(&env);

    for x in ["web", "api"] {
        assert!(!env.repo(x).join("target").exists(), "{x}");
    }
    assert!(outside.join("target/built").exists());
    fs::remove_file(env.repo("docs")).unwrap();
    ws.slim(&env); // a repo's folder that is missing is skipped
}
