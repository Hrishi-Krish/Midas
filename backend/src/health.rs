//! Whether this computer has what Midas needs, and how to get what is missing. It only looks.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{Config, Ctx, TEST, TRY, Tools};
use crate::envs::answers;
use crate::process::{self, Out, Res, capture};
use crate::project::Service;
use crate::util::{expand, head, realpath, which};
use crate::{demo, os};

/// For the whole look: the page waits for it.
const ALL: Duration = Duration::from_secs(9);
/// For each command of Claude, which can take some seconds to start.
const CLAUDE: Duration = Duration::from_secs(6);
/// For each command of git.
const GIT: Duration = Duration::from_secs(3);

/// How bad a row is. This order puts what is wrong first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Building cannot work.
    Fix,
    /// A part may not work.
    Look,
    Ok,
}

/// One thing that was looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub name: String,
    pub level: Level,
    pub detail: String,
    /// What to do, with commands between backticks. Empty if there is nothing to do.
    pub fix: String,
}

fn row(name: &str, level: Level, detail: impl Into<String>, fix: impl Into<String>) -> Row {
    Row {
        name: name.into(),
        level,
        detail: detail.into(),
        fix: fix.into(),
    }
}

/// Does the work on a thread of its own, so that nobody has to wait for it.
fn later<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(job());
    });
    rx
}

/// What came back by `end`. None: too late.
fn by<T>(rx: &Receiver<T>, end: Instant) -> Option<T> {
    rx.recv_timeout(end.saturating_duration_since(Instant::now()))
        .ok()
}

/// Looks at everything, what is wrong first. Takes at most about [`ALL`].
pub fn look(home: &Path, project: Option<&str>, tools: &Tools) -> Vec<Row> {
    let end = Instant::now() + ALL;
    let program = tools.claude.clone();
    let claude = {
        let (home, project) = (home.to_path_buf(), project.map(str::to_string));
        later(move || agents_row(&home, project.as_deref(), &program))
    };
    let git = later(git_row);
    let settings = {
        let (home, project) = (home.to_path_buf(), project.map(str::to_string));
        later(move || Ctx::settings(&home, project.as_deref()))
    };
    let (mut rows, mut disk, mut cfg) = (vec![], None, None);
    let unread = |name| {
        row(
            name,
            Level::Look,
            "Could not be checked, because config.json cannot be read.",
            "",
        )
    };
    match by(&settings, end).unwrap_or_else(|| Err("config.json could not be read in time.".into()))
    {
        Ok(read) => {
            let copy = read.clone();
            disk = Some(later(move || disk_row(&copy)));
            cfg = Some(read);
        }
        Err(why) => rows.push(row(
            "Settings",
            Level::Fix,
            why,
            "Correct config.json, then look again.",
        )),
    }
    let (git_found, git) = by(&git, end).unwrap_or_else(|| {
        let late = row(
            "git",
            Level::Fix,
            "It does not answer.",
            "Run `git --version` in a terminal to see why.",
        );
        (Git::Broken, late)
    });
    // reading a project calls git without a limit, so not with a git that hangs
    let reading = cfg.filter(|_| git_found != Git::Broken).map(|cfg| {
        let home = home.to_path_buf();
        later(move || Ctx::read(&home, cfg))
    });
    let (needs, rest) = match &reading {
        Some(job) => project_rows(job, git_found, end),
        None if disk.is_some() => (
            vec![],
            vec![row(
                "Project",
                Level::Look,
                "Could not be checked, nor its programs, ports and base branches, because git does not work.",
                "",
            )],
        ),
        None => (vec![], vec![unread("Project")]),
    };
    let disk = match disk {
        Some(job) => by(&job, end).unwrap_or_else(unmeasured),
        None => unread("Disk space"),
    };
    let claude = by(&claude, end).unwrap_or_else(|| {
        row(
            "Claude Code",
            Level::Fix,
            "It does not answer.",
            "Run `claude --version` in a terminal to see why.",
        )
    });
    let mut all = rows;
    all.extend([claude, git]);
    all.extend(needs);
    all.push(disk);
    all.extend(rest);
    all.sort_by_key(|x| x.level);
    all
}

/// The rows that need the project: its programs, and then the ports, the project itself and its base branches.
fn project_rows(
    reading: &Receiver<Result<Ctx, String>>,
    git: Git,
    end: Instant,
) -> (Vec<Row>, Vec<Row>) {
    let ctx = match by(reading, end) {
        Some(Ok(ctx)) => ctx,
        Some(Err(why)) => {
            let fix = "Correct the project's folder, its repositories or its project file, then look again.";
            return (vec![], vec![row("Project", Level::Fix, why, fix)]);
        }
        None => {
            let fix = "Check that its disk and git answer, then look again.";
            let late = "Reading the project took too long.";
            return (vec![], vec![row("Project", Level::Fix, late, fix)]);
        }
    };
    let wanted = ctx.project.needs.clone();
    let needs = later(move || wanted.iter().map(|x| need_row(x)).collect::<Vec<_>>());
    let wanted = ports_of(&ctx.project.services);
    let ports = later(move || ports_row(&wanted));
    let bases: Vec<(String, String, PathBuf, Receiver<Row>)> = ctx
        .project
        .repos
        .iter()
        .map(|r| {
            let (name, key) = (format!("Base branch: {}", r.name), r.key.clone());
            let (folder, base) = (ctx.repo(r), r.base.clone());
            let job = {
                let (name, key, folder) = (name.clone(), key.clone(), folder.clone());
                later(move || match git {
                    Git::Missing => row(
                        &name,
                        Level::Look,
                        "Could not be checked, because git was not found.",
                        "",
                    ),
                    _ => base_row(&name, &key, &folder, &base),
                })
            };
            (name, key, folder, job)
        })
        .collect();

    let slow = |name, what| vec![row(name, Level::Look, what, "")];
    let needs = by(&needs, end)
        .unwrap_or_else(|| slow("Programs the project needs", "Checking them took too long."));
    let mut rest: Vec<Row> = match by(&ports, end) {
        Some(found) => found.into_iter().collect(),
        None => slow("Ports for test builds", "Asking them took too long."),
    };
    let name = format!("{}, {}", ctx.project.name, ctx.root.display());
    rest.push(row("Project", Level::Ok, name, ""));
    rest.extend(bases.into_iter().map(|(name, key, folder, job)| {
        by(&job, end).unwrap_or_else(|| silent_git(&name, &key, &folder))
    }));
    (needs, rest)
}

/// What a command printed first.
fn first_line(text: &str) -> &str {
    head(text.trim().lines().next().unwrap_or(""), 200)
}

/// Why a program that was found cannot be used.
fn unusable(name: &str, command: &str, at: &Path, ran: Res<Out>) -> Result<String, Row> {
    let what = match ran {
        Ok(x) if x.ok => return Ok(first_line(&x.out).into()),
        Ok(_) => "does not work",
        Err(_) => "does not answer",
    };
    Err(row(
        name,
        Level::Fix,
        format!("Found at {}, but it {what}.", at.display()),
        format!("Run `{command} --version` in a terminal to see why."),
    ))
}

/// Only this is read of what `claude auth status` says: the rest names the account.
#[derive(Deserialize)]
struct SignIn {
    #[serde(rename = "loggedIn")]
    logged_in: Option<bool>,
}

fn signed_in(status: &str) -> Option<bool> {
    serde_json::from_str::<SignIn>(status).ok()?.logged_in
}

/// Claude Code, or in the demo what stands in for it. There Claude is not even asked for its version.
fn agents_row(home: &Path, project: Option<&str>, program: &str) -> Row {
    let demo = Ctx::settings(home, project).is_ok_and(|cfg| demo::of(&cfg).is_some());
    if demo {
        let detail = "Scripted for this demo, so Claude Code is not needed.";
        return row("Agents", Level::Ok, detail, "");
    }
    claude_row(program)
}

fn claude_row(program: &str) -> Row {
    const NAME: &str = "Claude Code";
    let Some(at) = which(program) else {
        return row(NAME, Level::Fix, "Not found.", os::how_to_install("claude"));
    };
    let ask = |args: &'static [&str]| {
        let mut c = process::claude(program);
        c.args(args);
        move || capture(c, None, false, CLAUDE)
    };
    let status = later(ask(&["auth", "status"]));
    let version = match unusable(NAME, "claude", &at, ask(&["--version"])()) {
        Ok(x) => x,
        Err(row) => return row,
    };
    // signed out comes with exit code 1, so the answer counts whatever the code is
    let status = status.recv().ok().and_then(Result::ok);
    match status.and_then(|x| signed_in(&x.out)) {
        Some(true) => row(NAME, Level::Ok, format!("{version}, signed in."), ""),
        Some(false) => row(
            NAME,
            Level::Fix,
            format!("{version}, signed out."),
            "Run `claude auth login`.",
        ),
        None => row(
            NAME,
            Level::Look,
            format!("{version}. Whether it is signed in could not be read."),
            "If agents cannot start, update Claude Code or run `claude auth login`.",
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Git {
    Works,
    Missing,
    Broken,
}

/// git is run and not only looked up: macOS has one that only asks to install the developer tools.
fn git_row() -> (Git, Row) {
    let Some(at) = which("git") else {
        let missing = row("git", Level::Fix, "Not found.", os::how_to_install("git"));
        return (Git::Missing, missing);
    };
    let mut c = Command::new(os::program("git"));
    c.arg("--version");
    match unusable("git", "git", &at, capture(c, None, false, GIT)) {
        Ok(version) => (Git::Works, row("git", Level::Ok, version, "")),
        Err(row) => (Git::Broken, row),
    }
}

/// Err with what is wrong and what to do, if git cannot be used.
pub fn need_git() -> Result<(), String> {
    match git_row() {
        (Git::Works, _) => Ok(()),
        (_, row) => Err(format!("git: {} {}", row.detail, row.fix)),
    }
}

fn need_row(program: &str) -> Row {
    match which(program) {
        Some(at) => row(program, Level::Ok, at.display().to_string(), ""),
        None => row(
            program,
            Level::Fix,
            "Not found.",
            os::how_to_install(program),
        ),
    }
}

fn unmeasured() -> Row {
    row(
        "Disk space",
        Level::Look,
        "The free space could not be measured.",
        "",
    )
}

fn disk_row(cfg: &Config) -> Row {
    let data: PathBuf = cfg
        .data
        .as_ref()
        .map_or_else(os::data_dir, |x| realpath(&expand(x)));
    // the folder may not be there yet
    let Some(free) = data
        .ancestors()
        .find(|x| x.exists())
        .and_then(os::free_disk)
    else {
        return unmeasured();
    };
    let (free, need) = (free as f64, cfg.min_free_disk_gb);
    let detail = format!("{:.1} GB free, {need} GB needed.", free / 1e9);
    if free < need * 1e9 {
        let fix = "Free some space, or lower \"Free disk space to keep\" in Settings.";
        row("Disk space", Level::Fix, detail, fix)
    } else {
        row("Disk space", Level::Ok, detail, "")
    }
}

/// The ports that a test or *Try it* would take.
fn ports_of(services: &[Service]) -> BTreeSet<u16> {
    services
        .iter()
        .flat_map(|s| [s.port_in(TEST), s.port_in(TRY)])
        .flatten()
        .collect()
}

fn ports_row(ports: &BTreeSet<u16>) -> Option<Row> {
    const NAME: &str = "Ports for test builds";
    if ports.is_empty() {
        return None;
    }
    // side by side: each has a short limit of its own
    let used: Vec<String> = std::thread::scope(|s| {
        let asked: Vec<_> = ports
            .iter()
            .map(|&p| (p, s.spawn(move || answers(p))))
            .collect();
        asked
            .into_iter()
            .filter_map(|(p, job)| job.join().unwrap_or(false).then(|| p.to_string()))
            .collect()
    });
    Some(if used.is_empty() {
        let all: Vec<String> = ports.iter().map(u16::to_string).collect();
        let are = if all.len() == 1 { "is" } else { "are" };
        row(
            NAME,
            Level::Ok,
            format!("{} {are} free.", all.join(", ")),
            "",
        )
    } else {
        let detail = format!(
            "In use: {}. A test or Try it may be running; otherwise another program has it.",
            used.join(", ")
        );
        row(NAME, Level::Look, detail, "")
    })
}

fn see_why(folder: &Path) -> String {
    format!("Run `git status` in {} to see why.", folder.display())
}

fn silent_git(name: &str, key: &str, folder: &Path) -> Row {
    let detail = format!("git does not answer in {key}.");
    row(name, Level::Fix, detail, see_why(folder))
}

/// Whether the branch that new work starts from is in the user's checkout. Nothing is fetched.
fn base_row(name: &str, key: &str, folder: &Path, base: &str) -> Row {
    let has = |what: &str| {
        let mut c = Command::new(os::program("git"));
        c.arg("-C").arg(folder).args([
            "rev-parse",
            "-q",
            "--verify",
            &format!("{what}^{{commit}}"),
        ]);
        capture(c, None, false, GIT)
    };
    let at = folder.display();
    let wrong = |detail: String, fix: String| row(name, Level::Fix, detail, fix);
    let Ok(found) = has(base) else {
        return silent_git(name, key, folder);
    };
    if found.ok {
        return row(name, Level::Ok, base, "");
    }
    // git says nothing about a branch that is not there, and something about everything else
    if !found.err.trim().is_empty() {
        let why = first_line(&found.err);
        return wrong(format!("git cannot read {key}: {why}"), see_why(folder));
    }
    let fix = if let Some(branch) = base.strip_prefix("origin/") {
        format!(
            "Run `git fetch origin {branch}` in {at}, or set another \"base\" in the project file."
        )
    } else {
        match has("HEAD") {
            Ok(x) if x.ok => {
                format!("Make that branch in {at}, or set another \"base\" in the project file.")
            }
            Ok(_) => format!("Make a first commit in {at}."),
            Err(_) => return silent_git(name, key, folder),
        }
    };
    wrong(format!("{key} has no branch {base}."), fix)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn what_is_wrong_sorts_first() {
        let mut all = [Level::Ok, Level::Look, Level::Fix];
        all.sort_unstable();
        assert_eq!(all, [Level::Fix, Level::Look, Level::Ok]);
    }

    #[test]
    fn a_job_that_is_late_is_not_waited_for() {
        let job = later(|| std::thread::sleep(Duration::from_secs(5)));
        assert_eq!(by(&job, Instant::now() + Duration::from_millis(20)), None);
    }

    #[test]
    fn only_a_clear_sign_in_answer_counts() {
        for (answer, want) in [
            (r#"{"loggedIn": true, "email": "a@b.c"}"#, Some(true)),
            (r#"{"loggedIn": false}"#, Some(false)),
            (r#"{"email": "a@b.c"}"#, None),
            ("Logged in as a@b.c", None),
        ] {
            assert_eq!(signed_in(answer), want, "{answer}");
        }
    }

    fn service(port: u16) -> Service {
        Service {
            port: Some(port),
            ..Service::default()
        }
    }

    #[test]
    fn a_test_port_in_use_is_named() {
        let (taken, p) = loop {
            let taken = TcpListener::bind("127.0.0.1:0").unwrap();
            let p = taken.local_addr().unwrap().port();
            if p > 100 {
                break (taken, p);
            }
        };
        let row = ports_row(&ports_of(&[service(p - 100)])).unwrap();
        assert_eq!(row.level, Level::Look, "{row:?}");
        assert!(row.detail.contains(&p.to_string()), "{row:?}");
        drop(taken);
    }

    #[test]
    fn two_services_on_one_port_count_once() {
        let ports = ports_of(&[service(8000), service(8000)]);
        assert_eq!(ports, BTreeSet::from([8100, 8102]));
    }

    #[test]
    fn a_port_too_high_to_shift_gives_no_row() {
        assert_eq!(ports_row(&ports_of(&[service(65500)])), None);
    }
}
