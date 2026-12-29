//! The local web server: the page, and what it reads and does.
use std::io::Read;
use std::sync::Arc;

use serde_json::{Value, json};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::runner::Runner;
use crate::skills::{self, Place};
use crate::util::{decode, field};
use crate::{accounts, health, panel, re, services};

/// Starts answering in the background. Returns the page's address.
pub fn serve(runner: &Arc<Runner>, port: u16) -> Result<String, String> {
    let srv = Server::http(("127.0.0.1", port)).map_err(|e| format!("Port {port}: {e}"))?;
    let port = srv.server_addr().to_ip().map_or(port, |a| a.port());
    let url = format!("http://localhost:{port}/#{}", runner.token);
    let runner = runner.clone();
    std::thread::spawn(move || {
        for req in srv.incoming_requests() {
            let runner = runner.clone();
            std::thread::spawn(move || answer(&runner, req, port));
        }
    });
    Ok(url)
}

/// Takes the same time for every wrong token.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0
}

/// This page can instruct agents that run commands, so other sites must not reach it.
fn allowed(runner: &Runner, req: &Request, port: u16) -> bool {
    let get = |name: &'static str| {
        req.headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map_or("", |h| h.value.as_str())
    };
    [format!("127.0.0.1:{port}"), format!("localhost:{port}")]
        .iter()
        .any(|h| h == get("Host"))
        && same(get("X-Token"), &runner.token)
}

/// What a refused request is told. The page shows it when a button is pressed with an old key.
const REFUSED: &str = "This window is out of date. Close it and open Midas again.";

fn answer(runner: &Arc<Runner>, mut req: Request, port: u16) {
    let url = req.url().to_string();
    let ok = allowed(runner, &req, port);
    let (code, body, kind) = match req.method() {
        Method::Get if url.split('?').next() == Some("/") => {
            // read each time, so page edits show on reload
            (200, runner.ctx.page(), "text/html")
        }
        Method::Get => match ok.then(|| read(runner, &url)).flatten() {
            Some(v) => (200, v.to_string(), "application/json"),
            None => (
                403,
                json!({"error": REFUSED}).to_string(),
                "application/json",
            ),
        },
        Method::Post if ok => {
            let mut raw = vec![];
            let got = req.as_reader().take(1_000_000).read_to_end(&mut raw);
            let done = got
                .map_err(|e| e.to_string())
                .and_then(|_| serde_json::from_slice(&raw).map_err(|e| e.to_string()))
                .and_then(|d| act(runner, &d));
            match done {
                Ok(why) => (200, json!({"error": why}).to_string(), "application/json"),
                Err(e) => (400, json!({"error": e}).to_string(), "application/json"),
            }
        }
        _ => (
            403,
            json!({"error": REFUSED}).to_string(),
            "application/json",
        ),
    };
    let mut out = Response::from_string(body).with_status_code(code);
    for (k, v) in [
        ("Content-Type", format!("{kind}; charset=utf-8").as_str()),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Frame-Options", "DENY"),
    ] {
        if let Ok(h) = Header::from_bytes(k, v) {
            out.add_header(h);
        }
    }
    let _ = req.respond(out);
}

fn act(runner: &Arc<Runner>, d: &Value) -> Result<Option<String>, String> {
    if d["action"] == "signin" {
        let (active, trying) = runner.running();
        return accounts::sign_in(
            &runner.ctx,
            active.as_ref(),
            trying.as_ref(),
            &field(d, "where"),
            &field(d, "email"),
        )
        .map_err(|e| e.0);
    }
    if field(d, "action").starts_with("skill-") {
        return Ok(runner.skill_action(d));
    }
    runner.action(d)
}

fn read(runner: &Arc<Runner>, url: &str) -> Option<Value> {
    let known = |id: &str| runner.lock().s.features.contains_key(id);
    match url {
        "/state" => return Some(runner.view()),
        "/usage" => return Some(runner.usage_view()),
        "/docs" => return Some(runner.docs()),
        "/settings" => return Some(runner.ctx.settings_view()),
        "/health" => {
            let root = runner.ctx.root.to_string_lossy();
            return Some(json!(health::look(
                &runner.ctx.home,
                Some(&root),
                &runner.ctx.tools
            )));
        }
        "/accounts" => {
            let (active, trying) = runner.running();
            return Some(accounts::view(
                &runner.ctx,
                active.as_ref(),
                trying.as_ref(),
            ));
        }
        "/skills" => {
            return Some(json!({"places": [
                skills::view(&runner.ctx, Place::Project),
                skills::view(&runner.ctx, Place::Personal),
            ], "budget": runner.ctx.cfg().skill_budget_usd, "kept": skills::kept(&runner.ctx)}));
        }
        "/skill-draft" => return Some(runner.craft()),
        _ => {}
    }
    if let Some(m) = re!(r"^/skill(-check)?/(project|personal)/([^/]+)$").captures(url) {
        let (place, name) = (Place::parse(&m[2]).ok()?, decode(&m[3]));
        let done = if m.get(1).is_some() {
            skills::check(&runner.ctx, place, &name)
        } else {
            skills::open(&runner.ctx, place, &name)
        };
        return Some(done.unwrap_or_else(|e| json!({"error": e.0})));
    }
    if let Some(m) = re!(r"^/log/(\w+)$")
        .captures(url)
        .filter(|m| runner.ctx.project.service(&m[1]).is_some())
    {
        return Some(
            json!({"text": services::log(&runner.ctx, runner.running().0.as_ref(), &m[1])}),
        );
    }
    let m = re!(r"^/(task|doc|changes|draft|commit)/([A-Z0-9-]+)(?:/([\w./-]+))?$")
        .captures(url)
        .filter(|m| known(&m[2]))?;
    let (fid, rest) = (&m[2], m.get(3).map(|x| x.as_str()));
    match (&m[1], rest) {
        ("task", None) => Some(runner.task(fid)),
        ("changes", None) => Some(runner.changes(fid)),
        ("draft", None) => Some(runner.read(fid, |f| json!(f.git.draft))),
        ("doc", Some(name)) => {
            let f = runner.read(fid, Clone::clone);
            Some(json!({"text": panel::document(&f, name), "docs": panel::documents(&f)}))
        }
        ("commit", Some(x)) => {
            let (repo, sha) = x
                .split_once('/')
                .filter(|(r, s)| runner.ctx.project.has(r) && re!(r"^[0-9a-f]{40}$").is_match(s))?;
            Some(runner.shown(fid, repo, sha))
        }
        _ => None,
    }
}
