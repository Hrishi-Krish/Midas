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
    let text = envs::http(std::time::Duration::from_secs(5))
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
