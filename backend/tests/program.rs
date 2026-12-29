//! The program itself: that it starts, answers only its own page, stops, and hands nothing on.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use midas::state::{Env, Feature, Land, State, Texts};

/// What came back, if anything did.
fn try_get(port: u16, path: &str, token: &str) -> String {
    let mut out = String::new();
    if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
        let _ = write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nX-Token: {token}\r\nConnection: close\r\n\r\n"
        );
        let _ = s.read_to_string(&mut out);
    }
    out
}

fn get(port: u16, path: &str, token: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nX-Token: {token}\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    out
}

/// A folder for Midas itself, set up for the project in `d`, and the port it will use.
fn home(d: &Path) -> (PathBuf, u16) {
    let home = d.join("home");
    std::fs::create_dir_all(home.join("backend")).unwrap();
    std::os::unix::fs::symlink(common::home().join("ui"), home.join("ui")).unwrap();
    std::os::unix::fs::symlink(
        common::home().join("backend/prompts"),
        home.join("backend/prompts"),
    )
    .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(common::home().join("config.json")).unwrap())
            .unwrap();
    (
        cfg["project"],
        cfg["data"],
        cfg["ui_port"],
        cfg["min_free_disk_gb"],
    ) = (
        d.join("Mimir").to_str().into(),
        d.join("data").to_str().into(),
        port.into(),
        0.into(),
    );
    cfg.as_object_mut().unwrap().remove("profile");
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    (home, port)
}

#[test]
fn starts_answers_and_keeps_its_token_from_the_agents() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    common::ctx(&d); // makes the folders
    let (home, port) = home(&d);
    // the first agent writes down what it was given
    let bin = d.join("bin");
    std::fs::create_dir(&bin).unwrap();
    common::script(
        &bin.join("claude"),
        &format!(
            "#!/bin/sh\nenv > '{0}/env.tmp'; mv '{0}/env.tmp' '{0}/env'\nexit 1\n",
            d.display()
        ),
    );
    let mut p = Command::new(env!("CARGO_BIN_EXE_midas"))
        .args(["run", "--no-open"])
        .current_dir(&home)
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("MIDAS_HOME", &home)
        .env("MIDAS_URL_FILE", d.join("url"))
        .env("AUTOBUILD_TOKEN", "secret-token")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let wait = |file: &str| {
        let end = Instant::now() + Duration::from_secs(20);
        while !d.join(file).exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(30));
        }
        std::fs::read_to_string(d.join(file)).unwrap_or_default()
    };
    let (url, env) = (wait("url"), wait("env"));
    let answers = [
        get(port, "/", ""),
        get(port, "/state", "secret-token"),
        get(port, "/state", "wrong"),
    ];
    // only now: each call of the stand-in writes `env` again
    let health = [
        get(port, "/health", "secret-token"),
        get(port, "/health", "wrong"),
    ];
    let docs = [
        get(port, "/docs", "secret-token"),
        get(port, "/docs", "wrong"),
    ];
    let settings = [
        get(port, "/settings", "secret-token"),
        get(port, "/settings", "wrong"),
    ];
    let send = |path: &str, token: &str, body: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "POST {path} HTTP/1.1\r\nHost: localhost:{port}\r\nX-Token: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };
    let refused = [
        get(port, "/state", "wrong"),
        send("/api", "wrong", r#"{"action":"pause"}"#),
    ];
    let check = Command::new(env!("CARGO_BIN_EXE_midas"))
        .args(["check", "--project"])
        .arg(d.join("Mimir"))
        .env("MIDAS_HOME", &home)
        .output()
        .unwrap();
    // SAFETY: the program was started above and has not been waited for.
    unsafe { libc::kill(p.id().cast_signed(), libc::SIGTERM) };
    let code = p.wait().unwrap();
    assert!(url.ends_with("#secret-token"), "{url}");
    assert!(
        env.contains("PATH=") && !env.contains("secret-token"),
        "{env}"
    );
    assert!(answers[0].starts_with("HTTP/1.1 200") && answers[0].contains("X-Frame-Options: DENY"));
    assert!(answers[1].starts_with("HTTP/1.1 200") && answers[2].starts_with("HTTP/1.1 403"));
    assert!(code.success() && !d.join("url").exists());
    assert!(
        health[0].starts_with("HTTP/1.1 200") && health[0].contains(r#""name":"git""#),
        "{}",
        health[0]
    );
    assert!(health[1].starts_with("HTTP/1.1 403"), "{}", health[1]);
    assert!(docs[0].starts_with("HTTP/1.1 200"), "{}", docs[0]);
    assert!(docs[1].starts_with("HTTP/1.1 403"), "{}", docs[1]);
    assert!(
        settings[0].starts_with("HTTP/1.1 200") && settings[0].contains(r#""key":"reply_minutes""#),
        "{}",
        settings[0]
    );
    assert!(settings[1].starts_with("HTTP/1.1 403"), "{}", settings[1]);
    for r in &refused {
        assert!(
            r.starts_with("HTTP/1.1 403")
                && r.contains(
                    r#"{"error":"This window is out of date. Close it and open Midas again."}"#
                ),
            "{r}"
        );
    }
    let said = String::from_utf8_lossy(&check.stdout);
    assert!(said.contains("git: git version"), "{said}");
}

/// Midas in a folder of its own, running a copy of the program, with a merged task whose `after_merge` is still to run.
/// Returns what `/state` says once an event holds `until`.
fn replaced_by(next: impl FnOnce(&Path), until: &str) -> serde_json::Value {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    common::ctx(&d); // makes the folders
    let project = d.join("Mimir/midas.json");
    let mut p: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&project).unwrap()).unwrap();
    p["after_merge"] = serde_json::json!(["mv '{root}/../next' '{root}/../midas'"]);
    std::fs::write(&project, p.to_string()).unwrap();
    let program = d.join("midas");
    std::fs::copy(env!("CARGO_BIN_EXE_midas"), &program).unwrap();
    next(&d.join("next"));
    let (home, port) = home(&d);
    let mut state = State::empty();
    let mut f = Feature::new("A-1", "t", "Must have", "line", &[]);
    f.status = "merged".into();
    f.work = Some(d.join("work").display().to_string());
    f.env = Some(Env {
        ws: d.display().to_string(),
        branch: "feat/x".into(),
        from: Texts::default(),
        bases: Texts::default(),
        start: None,
    });
    f.land = Some(Land {
        on: true,
        going: true,
        ..Land::default()
    });
    state.features.insert("A-1".into(), f);
    state.order.push("A-1".into());
    let mut queue = Feature::new("QUEUE", "Order", "", "", &[]);
    queue.steps.insert("triage".into(), serde_json::json!({}));
    state.triage = Some(queue);
    std::fs::create_dir_all(d.join("data")).unwrap();
    std::fs::write(
        d.join("data/state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let mut running = Command::new(&program)
        .args(["run", "--no-open"])
        .current_dir(&home)
        .env("MIDAS_HOME", &home)
        .env("MIDAS_URL_FILE", d.join("url"))
        .env("AUTOBUILD_TOKEN", "secret-token")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(40);
    let mut seen = serde_json::Value::Null;
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
        // nothing answers for a moment while it starts again
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            continue;
        }
        let answer = try_get(port, "/state", "secret-token");
        let Some((head, body)) = answer.split_once("\r\n\r\n") else {
            continue;
        };
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        seen = serde_json::from_str(body).unwrap_or_default();
        let events = seen["events"].to_string();
        // a new program writes that it started once more
        if events.contains(until)
            && (!until.contains("replaced") || events.matches("Program ").count() > 1)
        {
            break;
        }
    }
    // SAFETY: the program was started above and has not been waited for.
    unsafe { libc::kill(running.id().cast_signed(), libc::SIGTERM) };
    running.wait().unwrap();
    seen
}

#[test]
fn starts_again_as_the_new_program_after_it_replaced_itself() {
    let state = replaced_by(
        |next| {
            std::fs::copy(env!("CARGO_BIN_EXE_midas"), next).unwrap();
        },
        "Midas was replaced",
    );
    let events = state["events"].to_string();
    assert!(events.matches("Program ").count() > 1, "{events}");
    assert!(state["paused"].is_null(), "building goes on: {state}");
}

#[test]
fn stays_up_when_the_new_program_cannot_run() {
    let state = replaced_by(
        |next| {
            common::script(next, "#!/bin/sh\nexit 1\n");
        },
        "could not be started",
    );
    let events = state["events"].to_string();
    assert!(events.contains("could not be started"), "{events}");
    assert_eq!(events.matches("Program ").count(), 1, "{events}");
}
