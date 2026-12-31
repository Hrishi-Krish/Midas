//! The user's own copy of the project's services. No AI and no network.
//! They run either from the user's checkouts or from one task's workspace; `f` is that task, or None for the checkouts.
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Ctx, DEV};
use crate::envs::{self, answers};
use crate::os;
use crate::process::{EnvError, Proc, Res, capture, hold};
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

/// What a process file says, and whether that process still runs.
struct Noted {
    raw: String,
    pid: u32,
    up: bool,
}

/// None if there is no file, or it holds no process number.
fn noted(file: &Path) -> Option<Noted> {
    let raw = std::fs::read_to_string(file).ok()?;
    let mut lines = raw.lines();
    let pid = lines.next()?.trim().parse().ok()?;
    let up = os::alive(pid, lines.next());
    Some(Noted { raw, pid, up })
}

/// The process of a service, if it still is the one that was started: numbers are given out again after a restart.
fn pid(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> Option<u32> {
    noted(&pid_file(ctx, f, s)).filter(|n| n.up).map(|n| n.pid)
}

/// The process files of services that are being stopped. Their process is gone a moment before the file is.
static STOPPING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Keeps one process file in `STOPPING` for as long as it lives.
struct Stopping(PathBuf);

impl Stopping {
    fn mark(file: &Path) -> Self {
        hold(&STOPPING).push(file.to_path_buf());
        Self(file.to_path_buf())
    }
}

impl Drop for Stopping {
    fn drop(&mut self) {
        let mut all = hold(&STOPPING);
        if let Some(i) = all.iter().position(|x| *x == self.0) {
            all.swap_remove(i);
        }
    }
}

/// Whether a service ended by itself: nobody stopped it, and the computer was not started again since.
/// The order matters: first that it is gone, then that nobody is stopping it, then that the file is still the same.
fn ended(file: &Path, was: &Noted) -> bool {
    !was.up
        && !hold(&STOPPING).iter().any(|x| x == file)
        && os::booted().is_some_and(|boot| {
            file.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at > boot)
        })
        && std::fs::read_to_string(file).is_ok_and(|raw| raw == was.raw)
}

/// Remove a process file whose process is gone. False if it still runs.
fn forget(file: &Path) -> bool {
    match noted(file) {
        Some(n) if n.up => return false,
        Some(_) => drop(std::fs::remove_file(file)),
        None => {}
    }
    true
}

/// Wait up to 8 seconds for the end of the process, then remove its file.
fn gone(file: &Path) -> bool {
    let end = now() + 8.0;
    loop {
        if forget(file) {
            return true;
        }
        if now() >= end {
            return false;
        }
        sleep(Duration::from_millis(100));
    }
}

pub fn alive(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> bool {
    pid(ctx, f, s).is_some()
}

pub fn status(ctx: &Ctx, f: Option<&Feature>) -> Vec<Value> {
    let one = |s: &Service| {
        let file = pid_file(ctx, f, s);
        let was = noted(&file);
        let (up, port) = (was.as_ref().is_some_and(|w| w.up), s.port_in(DEV));
        let heard = port.map_or(up, answers);
        let state = match (up, heard) {
            (true, true) => "running",
            (true, false) => "starting",
            (false, true) => "taken",
            _ => "stopped",
        };
        let ended = state == "stopped" && was.is_some_and(|w| ended(&file, &w));
        json!({"id": s.id, "name": s.name, "port": port, "state": state, "ended": ended})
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

pub fn runnable(ctx: &Ctx, f: &Feature) -> bool {
    !ctx.project.services.is_empty() && f.env.as_ref().is_some_and(|e| envs::whole(ctx, e))
}

/// How the start of one service began.
enum Began {
    /// Its port is taken, so nothing was started. The text says so.
    Blocked(String),
    /// It already ran.
    Before,
    /// It was started, and this is what the start printed.
    Now(String),
}

/// Why a start was not good, with the last lines of the log.
fn why(ctx: &Ctx, f: Option<&Feature>, s: &Service, before: bool) -> String {
    let what = match s.port_in(DEV) {
        Some(p) if alive(ctx, f, s) => {
            format!("is running, but nothing answers on port {p} yet.")
        }
        _ if before => "ended by itself.".into(),
        _ if noted(&pid_file(ctx, f, s)).is_some() => "ended right after it was started.".into(),
        _ => "did not start.".into(),
    };
    let said = log(ctx, f, &s.id);
    let said = if said == NO_LOG { "" } else { said.trim_end() };
    let lines = last_lines(said, 20).join("\n");
    match tail(&lines, 1500) {
        // The log of a project's own start command may be elsewhere, so no log says nothing.
        "" if !s.start.is_empty() => format!("{} {what}", s.name),
        "" => format!("{} {what} It printed nothing.", s.name),
        lines => format!("{} {what} The last lines of its log:\n{lines}", s.name),
    }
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
        let mut began = vec![];
        for s in &all {
            let free = now() + 10.0; // a service that was just stopped can hold its port a moment longer
            while blocked(s) && now() < free {
                sleep(Duration::from_millis(300));
            }
            let how = match port(s) {
                Some(p) if blocked(s) => Began::Blocked(format!(
                    "Port {p} is in use by another program, so {} was not started.",
                    s.name
                )),
                _ if up(s) => Began::Before,
                _ => Began::Now(start(ctx, f, s)?),
            };
            began.push((*s, how));
        }
        // Without a port there is nothing to ask, so a new one has to stay up for a moment.
        let settled = now() + 2.0;
        let ready = |s: &Service, how: &Began| match (port(s), how) {
            (Some(p), _) => answers(p),
            (None, Began::Now(_)) => now() >= settled,
            (None, _) => true,
        };
        let waits = |(s, how): &(&Service, Began)| {
            !matches!(how, Began::Blocked(_)) && up(s) && !ready(s, how)
        };
        let end = now() + 45.0; // wait until they answer, so that "started" means usable
        while now() < end && began.iter().any(waits) {
            sleep(Duration::from_millis(500));
        }
        let mut good = true;
        for (s, how) in began {
            // One look for both the text and the result, so that they never disagree.
            let well = up(s) && port(s).is_none_or(answers);
            match how {
                Began::Blocked(said) => {
                    good = false;
                    text.push(said);
                }
                Began::Before if well => text.push(format!("{} was already running.", s.name)),
                Began::Now(out) if well => text.push(if out.trim().is_empty() {
                    format!("{} started.", s.name)
                } else {
                    out
                }),
                Began::Before => {
                    good = false;
                    text.push(why(ctx, f, s, true));
                }
                Began::Now(out) => {
                    good = false;
                    text.push(out);
                    text.push(why(ctx, f, s, false));
                }
            }
        }
        good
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

/// Start one service. Returns what the project's own start command printed.
fn start(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> Res<String> {
    // What is left of an earlier run would make a start that fails look like a service that ended.
    let file = pid_file(ctx, f, s);
    forget(&file);
    if !s.start.is_empty() {
        return Ok(capture(
            command(ctx, f, &s.start),
            None,
            true,
            Duration::from_secs(60),
        )?
        .out);
    }
    let log = log_file(ctx, f, s);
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
    Ok(String::new())
}

fn stop(ctx: &Ctx, f: Option<&Feature>, s: &Service) -> Res<String> {
    let file = pid_file(ctx, f, s);
    let _mark = Stopping::mark(&file);
    if !s.stop.is_empty() {
        let said = capture(
            command(ctx, f, &s.stop),
            None,
            true,
            Duration::from_secs(60),
        )?
        .out;
        gone(&file); // the command may return before the process has ended
        return Ok(said);
    }
    let Some(number) = pid(ctx, f, s) else {
        forget(&file);
        return Ok(format!("{} was not running.", s.name));
    };
    for at_once in [false, true] {
        os::end_group(number, at_once);
        if gone(&file) {
            return Ok(format!("{} stopped.", s.name));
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

const NO_LOG: &str = "No log yet."; // the page knows this text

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
        Err(_) => NO_LOG.into(),
    }
}
