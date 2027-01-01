//! A project that Midas knows nothing about: one git repository, from its copy to its services.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use common::{act, script, until};
use midas::config::{Config, Ctx, TEST};
use midas::envs::Services;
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

/// Two free ports `n` and `n + 100`, for the user's own copy and the test copy.
fn ports() -> u16 {
    loop {
        let p = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = p.local_addr().unwrap().port();
        if p < 60_000 && TcpListener::bind(("127.0.0.1", p + 100)).is_ok() {
            return p;
        }
    }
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
