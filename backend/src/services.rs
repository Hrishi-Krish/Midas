//! The user's own copy of the project's services. No AI and no network.
//! They run either from the user's checkouts or from one task's workspace; `f` is that task, or None for the checkouts.
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Ctx, DEV};
use crate::envs::{self, answers};
use crate::os;
use crate::process::{EnvError, Proc, Res, capture};
use crate::project::{Action, Service};
use crate::re;
use crate::state::Feature;
use crate::util::{last_lines, now, tail};

fn command(ctx: &Ctx, f: Option<&Feature>, line: &str) -> std::process::Command {
    ctx.command(line, &ctx.place(f), f.map(|f| f.id.as_str()), DEV)
}

/// The file with a service's process number. The project can have its own; otherwise it is in Midas's folder.
fn pid_file(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> PathBuf {
    if s.pid.is_empty() {
        let who = f.map_or("own", |f| &f.id);
        ctx.data.join("run").join(format!("{who}-{}.pid", s.id))
    } else {
        ctx.place(f).join(&s.pid)
    }
}

fn log_file(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> PathBuf {
    if s.log.is_empty() {
        pid_file(ctx, f, s).with_extension("log")
    } else {
        ctx.place(f).join(&s.log)
    }
}

/// The process of a service, if it still is the one that was started: numbers are given out again after a restart.
fn pid(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> Option<u32> {
    let raw = std::fs::read_to_string(pid_file(ctx, f, s)).ok()?;
    let mut lines = raw.lines();
    let pid = lines.next()?.trim().parse().ok()?;
    os::alive(pid, lines.next()).then_some(pid)
}

pub fn alive(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> bool {
    pid(ctx, f, s).is_some()
}

pub fn status(ctx: &Ctx, f: Option<&Feature>) -> Vec<Value> {
    let one = |s: &Service| {
        let (up, port) = (alive(ctx, f, s), s.port_in(DEV));
        let heard = port.map_or(up, answers);
        let state = match (up, heard) {
            (true, true) => "running",
            (true, false) => "starting",
            (false, true) => "taken",
            _ => "stopped",
        };
        json!({"id": s.id, "name": s.name, "port": port, "state": state})
    };
    ctx.project.services.iter().map(one).collect()
}

/// Branch of each repo, read straight from git's HEAD files.
pub fn branches(ctx: &Ctx, f: Option<&Feature>) -> Value {
    let read = |mut g: PathBuf| {
        if g.is_file() {
            let at = PathBuf::from(std::fs::read_to_string(&g).ok()?.split_once(':')?.1.trim());
            g = g.parent()?.join(at);
        }
        let head = std::fs::read_to_string(g.join("HEAD"))
            .ok()?
            .trim()
            .to_string();
        Some(if head.starts_with("ref:") {
            head.trim_start_matches("ref: refs/heads/").into()
        } else {
            format!("detached at {}", head.get(..8).unwrap_or(&head))
        })
    };
    let one = |r: &crate::project::Repo| {
        let branch = read(ctx.repo_in(f, r).join(".git"));
        (
            r.key.clone(),
            json!(branch.unwrap_or_else(|| "unknown".into())),
        )
    };
    Value::Object(ctx.project.repos.iter().map(one).collect())
}

/// Whether the task's services can be started from its folder. Copied dependencies that are
/// missing are copied when it is used, unless it is merged or deleted.
pub fn runnable(ctx: &Ctx, f: &Feature) -> bool {
    !ctx.project.services.is_empty()
        && f.env
            .as_ref()
            .is_some_and(|e| f.keeps_copies() && e.exists() || envs::whole(ctx, e))
}

/// start, stop or restart some services. Returns whether it worked and what was printed.
pub fn control(
    ctx: &Ctx,
    f: Option<&Feature>,
    action: &str,
    which: &[String],
) -> Res<(bool, String)> {
    let all: Vec<&Service> = which
        .iter()
        .filter_map(|x| ctx.project.service(x))
        .collect();
    let mut text = vec![];
    let up = |s: &Service| alive(ctx, f, s);
    let port = |s: &Service| s.port_in(DEV);
    let blocked = |s: &Service| !up(s) && port(s).is_some_and(answers);
    if action != "start" {
        for s in &all {
            text.push(stop(ctx, f, s)?);
        }
    }
    let good = if action == "stop" {
        !all.iter().any(|s| up(s))
    } else {
        for s in &all {
            let free = now() + 10.0; // a service that was just stopped can hold its port a moment longer
            while blocked(s) && now() < free {
                sleep(Duration::from_millis(300));
            }
            text.push(match port(s) {
                Some(p) if blocked(s) => format!(
                    "Port {p} is in use by another program, so {} was not started.",
                    s.name
                ),
                _ if up(s) => format!("{} was already running.", s.name),
                _ => start(ctx, f, s)?,
            });
        }
        let end = now() + 45.0; // wait until they answer, so that "started" means usable
        let waits = |s: &&Service| up(s) && port(s).is_some_and(|p| !answers(p));
        while now() < end && all.iter().any(waits) {
            sleep(Duration::from_millis(500));
        }
        all.iter().all(|s| up(s) && port(s).is_none_or(answers))
    };
    Ok((
        good,
        text.iter()
            .map(|x| x.trim())
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

fn start(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> Res<String> {
    if !s.start.is_empty() {
        return Ok(capture(
            command(ctx, f, &s.start),
            None,
            true,
            Duration::from_secs(60),
        )?
        .out);
    }
    let (file, log) = (pid_file(ctx, f, s), log_file(ctx, f, s));
    for x in [&file, &log] {
        if let Some(dir) = x.parent() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let out = std::fs::File::create(&log)?;
    let mut cmd = command(ctx, f, &s.run);
    if let Some(repo) = ctx.project.repo(&s.repo) {
        cmd.current_dir(ctx.repo_in(f, repo));
    }
    cmd.stdout(out.try_clone()?).stderr(out);
    let p = Proc::spawn(cmd).map_err(|e| EnvError(format!("{}: {e}", s.name)))?;
    let since = os::started(p.pid()).unwrap_or_default();
    std::fs::write(&file, format!("{}\n{since}\n", p.pid()))?;
    // Someone has to take note of its end, or it would still look alive. It goes on when Midas closes.
    std::thread::spawn(move || p.wait());
    Ok(format!("{} started.", s.name))
}

fn stop(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> Res<String> {
    if !s.stop.is_empty() {
        return Ok(capture(
            command(ctx, f, &s.stop),
            None,
            true,
            Duration::from_secs(60),
        )?
        .out);
    }
    let Some(number) = pid(ctx, f, s) else {
        return Ok(format!("{} was not running.", s.name));
    };
    for at_once in [false, true] {
        os::end_group(number, at_once);
        let end = now() + 8.0;
        while now() < end {
            if !alive(ctx, f, s) {
                let _ = std::fs::remove_file(pid_file(ctx, f, s));
                return Ok(format!("{} stopped.", s.name));
            }
            sleep(Duration::from_millis(100));
        }
    }
    Ok(format!("{} did not stop.", s.name))
}

/// One of the project's own buttons.
pub fn act(ctx: &Ctx, f: Option<&Feature>, a: &Action) -> Res<(bool, String)> {
    let r = capture(
        command(ctx, f, &a.run),
        None,
        true,
        Duration::from_secs(900),
    )?;
    let text = tail(r.out.trim(), 4000);
    Ok((
        r.ok,
        if text.is_empty() {
            "It printed nothing.".into()
        } else {
            text.into()
        },
    ))
}

pub fn log(ctx: &Ctx, f: Option<&Feature>, id: &str) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let s = ctx
            .project
            .service(id)
            .ok_or(std::io::ErrorKind::NotFound)?;
        let mut file = std::fs::File::open(log_file(ctx, f, s))?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(200_000)))?;
        let mut raw = vec![];
        file.read_to_end(&mut raw)?;
        Ok(raw)
    };
    match read() {
        Ok(raw) => last_lines(
            &re!(r"\x1b\[[0-9;?]*[A-Za-z]").replace_all(&String::from_utf8_lossy(&raw), ""),
            2_000,
        )
        .join("\n"),
        Err(_) => "No log yet.".into(),
    }
}
