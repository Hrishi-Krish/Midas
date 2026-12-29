//! What the demo project's own commands run, as `midas demo-part <what>`: its checks, services, accounts and sign-in.
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tiny_http::{Header, Request, Response, Server};

use super::project::ACCOUNTS;
use super::{folder, pause, prepare};
use crate::util::{decode, encode, local, now};

const PAGE: &str = include_str!("../../demo/page.html");
/// How often a service says that it is still there.
const BEAT: Duration = Duration::from_secs(15);
/// The lines that a service's log starts with, and the seconds between them.
const LINES: u32 = 40;
const BETWEEN: u32 = 7;

/// Runs one part. Returns the exit code.
pub fn main(args: &[String]) -> i32 {
    let demo = std::env::current_dir()
        .ok()
        .and_then(|x| folder(&crate::util::realpath(&x)));
    let Some(demo) = demo else {
        eprintln!("This is a part of `midas demo` and does nothing by itself.");
        return 1;
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["prepare"] => prepare::run(&demo),
        ["check", name] => check(name),
        ["serve", id @ ("api" | "web"), port] => port_of(port).and_then(|p| serve(&demo, id, p)),
        ["accounts"] => {
            println!("{}", accounts());
            Ok(())
        }
        ["sign-in", port] => port_of(port).map(|p| {
            let email = std::env::var("MIDAS_EMAIL").unwrap_or_default();
            println!("{}", sign_in(p, &email));
        }),
        _ => Err(format!("The demo has no part \"{}\".", args.join(" "))),
    };
    match done {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

fn port_of(text: &str) -> Result<u16, String> {
    text.parse()
        .map_err(|_| format!("\"{text}\" is not a port."))
}

/// What a check of that name prints when all is well.
fn said(name: &str) -> Option<[&'static str; 2]> {
    Some(match name {
        "ruff" => ["Checking lantern-api…", "All checks passed!"],
        "pytest" => ["..............", "14 passed in 2.31s"],
        "eslint" => ["Checking src/…", "No problems found."],
        "vitest" => ["Test Files  3 passed (3)", "     Tests  11 passed (11)"],
        _ => return None,
    })
}

fn check(name: &str) -> Result<(), String> {
    let lines = said(name).ok_or_else(|| format!("The demo has no check \"{name}\"."))?;
    for line in lines {
        pause(1.5);
        println!("{line}");
    }
    Ok(())
}

fn accounts() -> Value {
    let all =
        ACCOUNTS.map(|(email, name, role)| json!({"email": email, "name": name, "role": role}));
    json!({"accounts": all, "note": "Made-up people. No password is needed."})
}

fn sign_in(port: u16, email: &str) -> String {
    format!("http://localhost:{port}/?as={}", encode(email))
}

fn name_of(id: &str) -> &'static str {
    if id == "api" { "Backend" } else { "Frontend" }
}

fn log_line(at: f64, level: &str, id: &str, text: &str) -> String {
    format!(
        "{} {level:<8} {}: {text}",
        local(at).format("%Y-%m-%d %H:%M:%S"),
        name_of(id)
    )
}

/// The log that a service has when it starts, ending just now.
pub fn sample_log(id: &str) -> String {
    let start = now() - f64::from(LINES * BETWEEN);
    (0..LINES)
        .map(|i| {
            let (level, text) = if i % 13 == 5 {
                ("WARNING", "slow answer, 1240 ms".to_string())
            } else if i % 17 == 9 {
                (
                    "ERROR",
                    "could not reach the mail server (switched off in the demo)".to_string(),
                )
            } else {
                ("INFO", format!("handled request {}", 1000 + i))
            };
            log_line(start + f64::from(i * BETWEEN), level, id, &text) + "\n"
        })
        .collect()
}

/// A line of a service's log. Who reads it may be gone, which is no reason to stop.
fn tell(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "{text}").and_then(|()| out.flush());
}

fn serve(demo: &Path, id: &str, port: u16) -> Result<(), String> {
    let server = Server::http(("127.0.0.1", port)).map_err(|e| {
        format!(
            "The demo's {} could not use port {port}: {e}",
            name_of(id).to_lowercase()
        )
    })?;
    tell(&sample_log(id));
    tell(&(log_line(now(), "INFO", id, &format!("listening on port {port}")) + "\n"));
    let task = std::env::var("MIDAS_TASK").unwrap_or_default();
    let mut beat = Instant::now() + BEAT;
    loop {
        let wait = beat.saturating_duration_since(Instant::now());
        match server.recv_timeout(wait) {
            Ok(Some(request)) => {
                // without the query: it says who signed in
                let path = request.url().split('?').next().unwrap_or("/");
                let line = format!("{} {path}", request.method());
                tell(&(log_line(now(), "INFO", id, &line) + "\n"));
                answer(demo, id, &task, request);
            }
            Ok(None) => {}
            Err(e) => return Err(format!("The demo's service stopped: {e}")),
        }
        if Instant::now() >= beat {
            tell(&(log_line(now(), "INFO", id, "still here, nothing to do") + "\n"));
            beat = Instant::now() + BEAT;
        }
    }
}

fn answer(demo: &Path, id: &str, task: &str, request: Request) {
    let url = request.url();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let (code, kind, body) = match (id, path) {
        ("api", "/health") => (200, "application/json", r#"{"ok": true}"#.to_string()),
        ("web", "/") => (200, "text/html", page(demo, task, query)),
        _ => (404, "text/plain", "Nothing here.".to_string()),
    };
    let mut out = Response::from_string(body).with_status_code(code);
    if let Ok(h) = Header::from_bytes("Content-Type", format!("{kind}; charset=utf-8")) {
        out.add_header(h);
    }
    let _ = request.respond(out);
}

/// Text as it may stand in HTML. The user types titles on *Add a task*.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The id and title of a task, read anew each time: titles can change.
fn title(demo: &Path, task: &str) -> String {
    if task.is_empty() {
        return "Your own checkout".into();
    }
    let title = std::fs::read_to_string(demo.join("data/state.json"))
        .ok()
        .and_then(|x| serde_json::from_str::<Value>(&x).ok())
        .and_then(|x| Some(x["features"][task]["title"].as_str()?.to_string()));
    title.map_or_else(|| task.into(), |x| format!("{task} {x}"))
}

/// The page behind *Try it*. `query` says who is signed in.
fn page(demo: &Path, task: &str, query: &str) -> String {
    let email = query
        .split('&')
        .find_map(|x| x.strip_prefix("as="))
        .map(decode);
    let who = ACCOUNTS
        .iter()
        .find(|x| email.as_deref() == Some(x.0))
        .map_or_else(
            || "Nobody is signed in.".to_string(),
            |(_, name, role)| format!("Signed in as {name} ({role})."),
        );
    // the title last, so that nothing in it is filled in
    PAGE.replace("{{who}}", &escape(&who))
        .replace("{{task}}", &escape(&title(demo, task)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_shown_as_text() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("data")).unwrap();
        let state =
            json!({"features": {"ADD-001": {"title": "<script>alert(\"x\")</script> {{who}}"}}});
        std::fs::write(d.path().join("data/state.json"), state.to_string()).unwrap();
        let html = page(d.path(), "ADD-001", "");
        assert!(!html.contains("<script"), "{html}");
        assert!(
            html.contains("ADD-001 &lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; {{who}}"),
            "{html}"
        );
        assert!(page(d.path(), "", "").contains("Your own checkout"));
    }

    #[test]
    fn only_a_test_account_is_signed_in() {
        let d = tempfile::tempdir().unwrap();
        let known = page(d.path(), "", "as=mona%40example.com");
        assert!(known.contains("Signed in as Mona Manager"), "{known}");
        for query in ["as=eve%40example.com", "as=%3Cb%3E", ""] {
            let html = page(d.path(), "", query);
            assert!(html.contains("Nobody is signed in."), "{query}: {html}");
            assert!(!html.contains("<b>"), "{html}");
        }
    }

    #[test]
    fn the_accounts_have_the_shape_that_midas_reads() {
        let all = accounts();
        let listed = all["accounts"].as_array().unwrap();
        assert_eq!(listed.len(), 3);
        for x in listed {
            assert!(x["email"].is_string() && x["name"].is_string() && x["role"].is_string());
        }
    }

    #[test]
    fn signing_in_opens_an_address_on_this_computer() {
        assert_eq!(
            sign_in(8812, "lee@example.com"),
            "http://localhost:8812/?as=lee%40example.com"
        );
    }

    #[test]
    fn the_sample_log_has_something_to_find() {
        let log = sample_log("api");
        assert_eq!(log.lines().count(), 40);
        for part in ["WARNING", "ERROR", "INFO", "Backend:"] {
            assert!(log.contains(part), "{part}: {log}");
        }
    }
}
