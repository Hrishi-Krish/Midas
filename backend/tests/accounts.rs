//! Signing in as a test account, with a project whose own commands list them and sign in.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use common::{ctx, says, script};
use midas::accounts::{sign_in, view};
use midas::config::Ctx;
use midas::project::{Project, Service};
use midas::state::{Env, Feature};

struct World {
    d: tempfile::TempDir,
    ctx: Ctx,
    port: u16,
    _web: TcpListener,
}

/// Its service runs, as far as its process number says: this test's own.
fn up(at: &Path) {
    fs::create_dir_all(at).unwrap();
    fs::write(at.join("web.pid"), std::process::id().to_string()).unwrap();
}

fn task(id: &str, at: &Path) -> Feature {
    let mut f = Feature::new(id, "t", "", "", &[]);
    fs::create_dir_all(at.join(id)).unwrap();
    f.env = Some(Env {
        ws: at.join(id).display().to_string(),
        branch: "b".into(),
        from: indexmap::IndexMap::default(),
        bases: indexmap::IndexMap::default(),
        start: None,
    });
    f
}

impl World {
    fn new() -> World {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        let mut ctx = ctx(&p);
        // A task's copy gets a port some way above this one, so there has to be room for it.
        let (web, port) = std::iter::repeat_with(|| TcpListener::bind("127.0.0.1:0").unwrap())
            .map(|web| {
                let port = web.local_addr().unwrap().port();
                (web, port)
            })
            .find(|(_, port)| *port < u16::MAX - 1000)
            .unwrap();
        ctx.project = Arc::new(Project {
            services: vec![Service {
                id: "web".into(),
                name: "Web".into(),
                port: Some(port),
                pid: "web.pid".into(),
                ..Service::default()
            }],
            accounts: format!(
                r#"echo "$MIDAS_TASK" >> '{}/asked'; echo '{{"accounts": [{{"email": "l@example.com", "name": "L", "role": "learner"}}], "note": "N"}}'"#,
                p.display()
            ),
            sign_in: "echo working on it; echo \"http://localhost:{port:web}/in?who=$MIDAS_EMAIL\""
                .into(),
            ..Project::clone(&ctx.project)
        });
        ctx.tools.open = script(
            &p.join("open"),
            &format!("#!/bin/sh\necho \"$1\" >> '{}/opened'\n", p.display()),
        );
        up(&ctx.root);
        World {
            d,
            ctx,
            port,
            _web: web,
        }
    }
    fn lines(&self, file: &str) -> Vec<String> {
        fs::read_to_string(self.d.path().join(file))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }
    fn change(&mut self, how: impl FnOnce(&mut Project)) {
        how(Arc::make_mut(&mut self.ctx.project));
    }
}

#[test]
fn opens_the_browser_signed_in() {
    let w = World::new();
    let (a, b) = (task("A", w.d.path()), task("B", w.d.path()));
    up(&w.d.path().join("A"));
    for (opened, place) in (1..).zip(["dev", "try"]) {
        assert_eq!(
            sign_in(&w.ctx, Some(&a), Some(&b), place, "l@example.com").unwrap(),
            None
        );
        // The browser is started, not waited for: without this the second can write before the first.
        let end = Instant::now() + Duration::from_secs(20); // a busy computer may take a while
        while w.lines("opened").len() < opened {
            assert!(Instant::now() < end, "no browser was opened for {place}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert_eq!(
        w.lines("opened"),
        [w.port, w.port + 102].map(|p| format!("http://localhost:{p}/in?who=l@example.com"))
    );
}

#[test]
fn asks_the_copy_that_runs() {
    let w = World::new();
    let (a, b) = (task("A", w.d.path()), task("B", w.d.path()));
    let v = view(&w.ctx, Some(&a), Some(&b));
    assert_eq!(w.lines("asked"), ["A", "B"]);
    assert_eq!(
        v["places"][1],
        json!({"id": "try", "task": "B", "up": true, "note": "N",
            "accounts": [{"email": "l@example.com", "name": "L", "role": "learner"}]})
    );
    let v = view(&w.ctx, None, None);
    assert_eq!(v["places"].as_array().unwrap().len(), 1);
    assert_eq!(w.lines("asked"), ["A", "B", ""]);
}

#[test]
fn refuses_anyone_not_listed_and_a_copy_that_is_off() {
    let w = World::new();
    let go = |at, who| sign_in(&w.ctx, None, None, at, who).unwrap();
    says(go("dev", "real.colleague@example.org"), "not one of");
    says(go("try", "l@example.com"), "not running");
    fs::remove_file(w.ctx.root.join("web.pid")).unwrap();
    says(go("dev", "l@example.com"), "not running");
    assert!(w.lines("opened").is_empty());
}

#[test]
fn says_why_it_did_not_work_and_opens_nothing_elsewhere() {
    let mut w = World::new();
    for (line, part) in [
        (
            "echo first >&2; echo 'It is closed.' >&2; echo >&2; exit 1",
            "It is closed.",
        ),
        ("echo http://example.com/", "no address on this computer"),
        ("", "does not say how"),
    ] {
        w.change(|p| p.sign_in = line.into());
        says(
            sign_in(&w.ctx, None, None, "dev", "l@example.com").unwrap(),
            part,
        );
    }
    assert!(w.lines("opened").is_empty());
    w.change(|p| p.accounts = "echo nonsense".into());
    assert!(
        view(&w.ctx, None, None)["places"][0]["error"]
            .as_str()
            .unwrap()
            .contains("something else")
    );
}
