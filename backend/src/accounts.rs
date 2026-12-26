//! Sign in to a running copy of the project as a test account. The project file says who can, and how.
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Ctx, DEV, Slot, TRY};
use crate::envs::answers;
use crate::os;
use crate::process::{EnvError, Res, capture, detach};
use crate::services;
use crate::state::Feature;
use crate::util::{field, last_lines, merged, tail, which};

struct Place<'a> {
    slot: Slot,
    task: Option<&'a Feature>,
    up: bool,
}

/// The copies that Midas runs: the user's services, and a task opened with Try it.
fn places<'a>(
    ctx: &Ctx,
    active: Option<&'a Feature>,
    trying: Option<&'a Feature>,
) -> Vec<Place<'a>> {
    let mut with_port = ctx.project.services.iter().filter(|s| s.port.is_some());
    let mut out = vec![Place {
        slot: DEV,
        task: active,
        up: with_port
            .all(|s| services::alive(ctx, active, s) && s.port_in(DEV).is_some_and(answers)),
    }];
    out.extend(trying.map(|f| Place {
        slot: TRY,
        task: Some(f),
        up: true,
    }));
    out
}

/// Runs a line of the project file for one copy.
fn ask(ctx: &Ctx, p: &Place, line: &str, email: &str) -> Res<(bool, String)> {
    let mut c = ctx.command(
        line,
        &ctx.place(p.task),
        p.task.map(|f| f.id.as_str()),
        p.slot,
    );
    c.env("MIDAS_EMAIL", email);
    let r = capture(c, None, false, Duration::from_secs(60))?;
    Ok(if r.ok { (true, r.out) } else { (false, r.err) })
}

fn listed(ctx: &Ctx, p: &Place) -> Res<Value> {
    let (ok, said) = ask(ctx, p, &ctx.project.accounts, "")?;
    if !ok {
        return Err(EnvError(last_lines(said.trim(), 1).join("")));
    }
    serde_json::from_str::<Value>(&said)
        .ok()
        .filter(|v| v["accounts"].is_array())
        .ok_or_else(|| EnvError("The project's `accounts` command printed something else.".into()))
}

pub fn view(ctx: &Ctx, active: Option<&Feature>, trying: Option<&Feature>) -> Value {
    if ctx.project.accounts.is_empty() {
        return json!({"places": []});
    }
    let one = |p: &Place| {
        let base = json!({"id": p.slot.name, "task": p.task.map(|f| &f.id), "up": p.up});
        let more = match listed(ctx, p) {
            Ok(v) => json!({"accounts": v["accounts"], "note": v["note"]}),
            Err(e) => {
                json!({"accounts": [], "error": format!("The accounts could not be read. {}", tail(&e.0, 300))})
            }
        };
        merged(base, more)
    };
    let all = places(ctx, active, trying);
    json!({"places": all.iter().map(one).collect::<Vec<_>>()})
}

/// Opens the browser signed in. Returns what went wrong, or None. The address holds a session, so it is never logged or returned.
pub fn sign_in(
    ctx: &Ctx,
    active: Option<&Feature>,
    trying: Option<&Feature>,
    at: &str,
    email: &str,
) -> Res<Option<String>> {
    let say = |x: String| Ok(Some(x));
    if ctx.project.sign_in.is_empty() {
        return say("This project does not say how to sign in.".into());
    }
    let all = places(ctx, active, trying);
    let Some(p) = all.iter().find(|p| p.slot.name == at && p.up) else {
        return say(format!(
            "{} is not running there. Start it in Services first.",
            ctx.project.name
        ));
    };
    let known = listed(ctx, p)?;
    if !crate::util::list(&known, "accounts")
        .iter()
        .any(|a| field(a, "email") == email)
    {
        return say("That is not one of the test accounts.".into());
    }
    if which(&ctx.tools.open).is_none() {
        return say(format!(
            "{} is not available on this computer.",
            ctx.tools.open
        ));
    }
    let (ok, said) = ask(ctx, p, &ctx.project.sign_in, email)?;
    if !ok {
        return say(last_lines(said.trim(), 1).join(""));
    }
    let url = said.lines().last().unwrap_or("").trim();
    if !["http://localhost:", "http://127.0.0.1:"]
        .iter()
        .any(|x| url.starts_with(x))
    {
        return say("The project's `sign_in` command gave no address on this computer.".into());
    }
    let mut c = os::open(&ctx.tools.open, url);
    c.stdout(Stdio::null()).stderr(Stdio::null());
    detach(c)?;
    Ok(None)
}
