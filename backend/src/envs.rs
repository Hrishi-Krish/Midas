//! A task's own copy of the project: git worktrees, copied dependencies, checks and test services.
//! Nothing here changes the user's checkouts or services it did not start.
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use indexmap::IndexMap;

use crate::config::{Ctx, DEV, Slot, TEST};
use crate::os;
use crate::process::{EnvError, Out, Proc, Res, capture, hold};
use crate::project::{Check, Service};
use crate::re;
use crate::state::Env;
use crate::util::{head, last_lines, log_lines, now, random_hex, tail, which};

/// Check name to its failure lines. Empty: everything passed.
pub type Failures = IndexMap<String, Vec<String>>;
pub type Files = IndexMap<String, Vec<String>>;

fn try_sh(cmd: Command) -> Res<Out> {
    capture(cmd, None, true, Duration::from_secs(1800))
}

pub fn sh(cmd: Command) -> Res<String> {
    let line: Vec<_> = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|x| x.to_string_lossy().into_owned())
        .collect();
    named(cmd, &line.join(" "))
}

/// A line from the project file, for one copy.
pub fn run(ctx: &Ctx, line: &str, env: &Env, slot: Slot) -> Res<String> {
    let ws = Path::new(&env.ws);
    named(ctx.command(line, ws, Some(&task_of(env)), slot), line)
}

/// A task's id, which is the name of its folder.
fn task_of(env: &Env) -> String {
    Path::new(&env.ws)
        .file_name()
        .map_or(String::new(), |x| x.to_string_lossy().into_owned())
}

/// `line`: what the user is told that did not work.
pub fn named(cmd: Command, line: &str) -> Res<String> {
    let r = try_sh(cmd)?;
    if r.ok {
        Ok(r.out)
    } else {
        Err(EnvError(format!(
            "{} failed:\n{}",
            head(line, 160),
            tail(&r.out, 1500)
        )))
    }
}

pub fn git(repo: &Path, args: &[&str]) -> Res<String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(repo).args(args);
    sh(c)
}

fn branch(repo: &Path) -> Res<String> {
    Ok(git(repo, &["branch", "--show-current"])?.trim().into())
}
fn commit_at(repo: &Path) -> Res<String> {
    Ok(git(repo, &["rev-parse", "HEAD"])?.trim().into())
}

// ---- a task's folder ----
/// Holds what is being copied or removed: in the task's folder, but outside its repos, so that git never lists it.
const ASIDE: &str = ".aside";

/// Deletes what an interrupted copy or removal left.
fn clear_aside(ws: &Path) {
    let _ = fs::remove_dir_all(ws.join(ASIDE));
}

/// A place there for one folder or file. A new name each time, in case an old leftover could not be deleted.
fn aside(ws: &Path, at: &Path) -> std::io::Result<PathBuf> {
    let dir = ws.join(ASIDE);
    fs::create_dir_all(&dir)?;
    let name = at.file_name().unwrap_or_default().to_string_lossy();
    Ok(dir.join(format!("{name}-{}", random_hex(4))))
}

/// Copies what git ignores and a build needs. It is built outside the repos and put in place whole,
/// so git never lists an unfinished copy and it is never used.
fn copy_deps(ws: &Path, src: &Path, dst: &Path) -> Res<()> {
    if dst.exists() || !src.exists() {
        return Ok(());
    }
    if let Some(dir) = dst.parent() {
        fs::create_dir_all(dir)?;
    }
    // Earlier versions built the copy here, in the repo.
    let _ = fs::remove_dir_all(format!("{}.part", dst.display()));
    let part = aside(ws, dst)?;
    if src.is_file() {
        fs::copy(src, &part)?;
    } else {
        os::copy_tree(src, &part)?;
        let _ = fs::remove_dir_all(part.join(".vite"));
        if part.join("pyvenv.cfg").exists()
            && let Ok(bin) = fs::read_dir(part.join(os::VENV))
        {
            // Scripts and activate carry the original's path; left alone, the copy's pip would change the user's own.
            let (from, to) = (src.to_string_lossy(), dst.to_string_lossy());
            for x in bin
                .flatten()
                .filter(|x| x.file_type().is_ok_and(|t| t.is_file()))
            {
                let data = fs::read(x.path())?;
                if let Some(new) = swap(&data, from.as_bytes(), to.as_bytes()) {
                    fs::write(x.path(), new)?;
                }
            }
        }
    }
    fs::rename(&part, dst)?;
    Ok(())
}

/// Replace bytes, or None if there is nothing to replace.
fn swap(data: &[u8], from: &[u8], to: &[u8]) -> Option<Vec<u8>> {
    let (mut out, mut i, mut hit) = (Vec::with_capacity(data.len()), 0, false);
    while i < data.len() {
        if data[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
            hit = true;
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    hit.then_some(out)
}

/// Create (or finish creating) the task's workspace.
pub fn create(ctx: &Ctx, fid: &str, slug: &str, base: Option<&str>) -> Res<Env> {
    let (ws, branch) = (ctx.features.join(fid), format!("feat/{slug}"));
    fs::create_dir_all(&ws)?;
    let (mut bases, mut from) = (IndexMap::new(), IndexMap::new());
    clear_aside(&ws);
    for repo in &ctx.project.repos {
        let (src, dst) = (ctx.repo(repo), ws.join(&repo.key));
        if !dst.exists() {
            if let Some(name) = repo.base.strip_prefix("origin/") {
                let _ = git(&src, &["fetch", "origin", name]); // offline is fine: use the last fetch
            }
            git(
                &src,
                &[
                    "worktree",
                    "add",
                    "--no-track",
                    "-b",
                    &branch,
                    &dst.to_string_lossy(),
                    base.unwrap_or(&repo.base),
                ],
            )?;
        }
        bases.insert(repo.key.clone(), commit_at(&dst)?);
        from.insert(repo.key.clone(), repo.base.clone());
        for x in &repo.copy {
            copy_deps(&ws, &src.join(x), &dst.join(x))?;
        }
    }
    clear_aside(&ws);
    let (own, seen) = (ctx.root.join(".claude"), ws.join(".claude"));
    if own.exists() && !seen.exists() && os::link(&own, &seen).is_err() {
        os::copy_tree(&own, &seen)?;
    }
    let env = Env {
        ws: ws.to_string_lossy().into(),
        branch,
        from,
        start: Some(bases.clone()),
        bases,
    };
    for line in &ctx.project.prepare {
        run(ctx, line, &env, TEST)?;
    }
    Ok(env)
}

/// The user may have committed in an editor or terminal while no agent was working. Go on from there.
pub fn adopt(env: &mut Env) -> Res<()> {
    let repos: Vec<String> = env.bases.keys().cloned().collect();
    for repo in repos {
        let d = env.repo(&repo);
        if d.exists() && branch(&d)? == env.branch {
            env.start.get_or_insert_with(|| env.bases.clone());
            env.bases.insert(repo, commit_at(&d)?);
        }
    }
    Ok(())
}

/// Agents must not have moved the branch or committed.
pub fn assert_untouched(env: &Env) -> Res<()> {
    for (repo, base) in &env.bases {
        let d = env.repo(repo);
        if branch(&d)? != env.branch || commit_at(&d)? != *base {
            return Err(EnvError(format!(
                "{repo} is no longer on {} at its starting commit.",
                env.branch
            )));
        }
    }
    Ok(())
}

/// The files of each repo not committed yet, or with `whole` everything the task changed since it began.
pub fn changed(env: &Env, whole: bool) -> Res<Files> {
    let mut out = Files::new();
    for repo in env.bases.keys() {
        let d = env.repo(repo);
        let from = if whole {
            env.start(repo)
        } else {
            "HEAD".into()
        };
        let all = git(
            &d,
            &[
                "--no-optional-locks",
                "-c",
                "core.quotepath=off",
                "diff",
                "--name-only",
                &from,
            ],
        )? + &git(
            &d,
            &[
                "-c",
                "core.quotepath=off",
                "ls-files",
                "--others",
                "--exclude-standard",
            ],
        )?;
        let files: BTreeSet<&str> = all
            .split('\n')
            .filter(|x| !x.is_empty() && !x.contains("node_modules"))
            .collect();
        out.insert(repo.clone(), files.into_iter().map(String::from).collect());
    }
    Ok(out)
}

/// Remove a workspace that has no changes in it. Never removes one that does.
pub fn discard(ctx: &Ctx, env: &Env) -> Res<bool> {
    if changed(env, false)?.values().any(|x| !x.is_empty()) {
        return Ok(false);
    }
    assert_untouched(env)?;
    if env.bases.iter().any(|(r, now)| *now != env.start(r)) {
        return Ok(false); // committed work, perhaps nowhere else
    }
    for line in &ctx.project.remove {
        run(ctx, line, env, TEST)?;
    }
    for repo in &ctx.project.repos {
        let (own, copy) = (ctx.repo(repo), env.repo(&repo.key));
        git(
            &own,
            &["worktree", "remove", "--force", &copy.to_string_lossy()],
        )?;
        git(&own, &["branch", "-D", &env.branch])?;
    }
    let _ = fs::remove_dir_all(&env.ws);
    Ok(true)
}

/// After a merge, drop the copied dependencies and the build caches to save space. The code stays.
/// Each folder of dependencies is moved aside in one step first, so none is ever left half there.
pub fn slim(ctx: &Ctx, env: &Env) {
    let ws = Path::new(&env.ws);
    clear_aside(ws);
    for (at, _) in copies(ctx, env) {
        if !at.is_dir() {
            continue;
        }
        if let Err(e) = aside(ws, &at).and_then(|to| fs::rename(&at, to)) {
            tracing::warn!(folder = %at.display(), error = %e, "copied dependencies were not removed");
        }
    }
    clear_aside(ws);
    free_caches(ctx, env);
}

/// Drop what the checks built: folders that git ignores and that a tool marked as a cache. Saving space must
/// never hold up a merge, so what cannot be removed stays, with a warning.
fn free_caches(ctx: &Ctx, env: &Env) {
    for repo in &ctx.project.repos {
        let copy = env.repo(&repo.key);
        // A link may lead out of the task's folder. Without `.git`, git would answer for a repo further up.
        if !fs::symlink_metadata(&copy).is_ok_and(|m| m.is_dir()) || !copy.join(".git").exists() {
            continue;
        }
        for dir in caches(&copy) {
            let done = all_ignored(&copy, &dir).and_then(|yes| {
                if yes {
                    fs::remove_dir_all(&dir)?;
                }
                Ok(())
            });
            if let Err(e) = done {
                tracing::warn!(folder = %dir.display(), error = %e, "a build cache was not removed");
            }
        }
    }
}

/// The topmost folders in a repo that are marked as a cache. Follows no links, and leaves out `.git`, other repos
/// and Python environments: uv marks those too, but they do not build themselves again.
fn caches(repo: &Path) -> Vec<PathBuf> {
    let (mut found, mut todo) = (vec![], vec![repo.to_path_buf()]);
    while let Some(dir) = todo.pop() {
        let all = match fs::read_dir(&dir) {
            Ok(all) => all,
            Err(e) => {
                tracing::warn!(folder = %dir.display(), error = %e, "a folder was not searched for build caches");
                continue;
            }
        };
        for x in all.flatten() {
            let at = x.path();
            // The type is the entry's own, so a link to a folder is not one.
            if !x.file_type().is_ok_and(|t| t.is_dir())
                || x.file_name() == ".git"
                || at.join(".git").exists()
                || at.join("pyvenv.cfg").exists()
            {
                continue;
            }
            if tagged(&at) {
                found.push(at);
            } else {
                todo.push(at);
            }
        }
    }
    found
}

/// Whether a folder holds a valid `CACHEDIR.TAG` (bford.info/cachedir). A link does not count.
fn tagged(dir: &Path) -> bool {
    const SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let (tag, mut start) = (dir.join("CACHEDIR.TAG"), [0; SIGNATURE.len()]);
    fs::symlink_metadata(&tag).is_ok_and(|m| m.is_file())
        && fs::File::open(&tag)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut start))
            .is_ok()
        && start == *SIGNATURE
}

/// Whether git ignores everything in a folder: nothing there is tracked, new or excepted.
fn all_ignored(repo: &Path, dir: &Path) -> Res<bool> {
    let at = dir.strip_prefix(repo).ok().and_then(Path::to_str);
    let at = at.ok_or_else(|| EnvError("Git cannot be asked about this name.".into()))?;
    // Upper and lower case count as the same: on a Mac, git may know the folder under the other spelling.
    let known = git(
        repo,
        &[
            "--noglob-pathspecs",
            "--icase-pathspecs",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            at,
        ],
    )?;
    Ok(known.is_empty())
}

/// The copies that are gone and that the user's checkout still has. A repo that is gone itself is left alone.
fn lost(ctx: &Ctx, env: &Env) -> Vec<(PathBuf, PathBuf)> {
    ctx.project
        .repos
        .iter()
        .filter(|r| env.repo(&r.key).is_dir())
        .flat_map(|r| copies_of(ctx, env, r))
        .filter(|(at, own)| own.exists() && !at.exists())
        .collect()
}

/// Whether copied dependencies are gone that the user's checkout still has.
pub fn lacks(ctx: &Ctx, env: &Env) -> bool {
    !lost(ctx, env).is_empty()
}

/// Copies them again. What is there stays as it is.
///
/// # Errors
/// Which folder could not be copied, and why.
pub fn restore(ctx: &Ctx, env: &Env) -> Res<()> {
    let ws = Path::new(&env.ws);
    clear_aside(ws);
    for (at, own) in lost(ctx, env) {
        if let Err(e) = copy_deps(ws, &own, &at) {
            clear_aside(ws);
            let short = at.strip_prefix(ws).unwrap_or(&at);
            return Err(EnvError(format!("{}: {}", short.display(), e.0)));
        }
    }
    clear_aside(ws);
    Ok(())
}

/// What one repo of a copy was given besides the code: where it is there, and in the user's checkout.
fn copies_of(ctx: &Ctx, env: &Env, r: &crate::project::Repo) -> Vec<(PathBuf, PathBuf)> {
    let (own, copy) = (ctx.repo(r), env.repo(&r.key));
    let both = |x: &String| (copy.join(x), own.join(x));
    r.copy.iter().map(both).collect()
}

fn copies(ctx: &Ctx, env: &Env) -> Vec<(PathBuf, PathBuf)> {
    let all = ctx.project.repos.iter();
    all.flat_map(|r| copies_of(ctx, env, r)).collect()
}

/// Whether everything is still there that the copy needs to run.
pub fn whole(ctx: &Ctx, env: &Env) -> bool {
    env.exists()
        && copies(ctx, env)
            .iter()
            .all(|(at, own)| at.exists() || !own.exists())
}

/// Whether a file of this name holds the user's own settings, perhaps with passwords. The example is for everyone.
pub fn is_env(name: &str) -> bool {
    name == ".env" || name.starts_with(".env.") && name != ".env.example"
}

/// The .env files in these folders, at any depth, each once. Leaves out `.git` and the folder `skip`, and follows no links.
pub fn env_files(starts: &[PathBuf], skip: &Path) -> BTreeSet<PathBuf> {
    let (mut found, mut seen) = (BTreeSet::new(), HashSet::new());
    let mut todo = starts.to_vec();
    while let Some(dir) = todo.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let missed = |e: std::io::Error| {
            tracing::warn!(folder = %dir.display(), error = %e, "a folder was not searched for .env files");
        };
        let all = match fs::read_dir(&dir) {
            Ok(all) => all,
            Err(e) => {
                missed(e);
                continue;
            }
        };
        for x in all {
            let x = match x {
                Ok(x) => x,
                Err(e) => {
                    missed(e);
                    continue;
                }
            };
            let (at, name) = (x.path(), x.file_name());
            // The type is the entry's own, so a link to a folder is not one.
            if x.file_type().is_ok_and(|t| t.is_dir()) {
                if name != ".git" && at != skip {
                    todo.push(at);
                }
            } else if is_env(&name.to_string_lossy()) {
                found.insert(at);
            }
        }
    }
    found
}

/// Never committed: the user's standing files, and anything that looks like a secret or a leftover.
pub fn keep_out(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    is_env(name)
        || re!(r"(^|/)(CLAUDE|AGENTS)\.md$|(^|/)\.gitignore$|^\.(claude|gitnexus|run)/|^graphify-out/|^logs/|\.(pem|key|p12|pfx|dump|sqlite3?)$|(^|/)id_(rsa|ed25519)").is_match(file)
}

/// Commit the feature's changes on its own branch. Never pushes.
pub fn commit(env: &mut Env, message: &str) -> Res<()> {
    env.start.get_or_insert_with(|| env.bases.clone());
    for (repo, files) in changed(env, false)? {
        let files: Vec<&str> = files
            .iter()
            .map(String::as_str)
            .filter(|f| !keep_out(f))
            .collect();
        if !files.is_empty() {
            let d = env.repo(&repo);
            git(&d, &[&["add", "-A", "--"], &files[..]].concat())?;
            git(&d, &[&["commit", "-m", message, "--"], &files[..]].concat())?;
            env.bases.insert(repo, commit_at(&d)?);
        }
    }
    Ok(())
}

/// The project's web address, from its git remote.
pub fn web_url(repo: &Path) -> Res<String> {
    let u = git(repo, &["remote", "get-url", "origin"])?;
    let u = u.trim();
    let u = u.strip_suffix(".git").unwrap_or(u);
    Ok(
        match re!(r"^(?:ssh://)?git@([^:/]+)(?::\d+/|[:/])(.+)$").captures(u) {
            Some(m) => format!("https://{}/{}", &m[1], &m[2]),
            None if u.starts_with("http") => u.into(),
            None => String::new(),
        },
    )
}

// ---- local CI, no AI ----
/// Runs the project's checks. The slow ones run side by side.
pub fn checks(ctx: &Ctx, env: &Env, cancelled: &(dyn Fn() -> bool + Sync)) -> Res<Failures> {
    let files = changed(env, true)?;
    let bad = Mutex::new(Failures::new());
    let run = |name: String, check: &Check, dir: &Path| -> Res<()> {
        if cancelled() {
            return Ok(());
        }
        let mut cmd = ctx.command(&check.run, Path::new(&env.ws), Some(&task_of(env)), TEST);
        cmd.current_dir(dir).env("CI", "1").env("NO_COLOR", "1");
        let (p, mut pipe) = Proc::piped(cmd)?;
        hold(&ctx.running).push(p.clone());
        let timer = p.end_after(Duration::from_secs(2400));
        let mut raw = Vec::new();
        let began = now();
        let _ = std::io::Read::read_to_end(&mut pipe, &mut raw);
        let ok = p.wait();
        drop(timer);
        hold(&ctx.running).retain(|x| !Arc::ptr_eq(x, &p));
        if !ok {
            let text = if now() - began >= 2400.0 {
                "timed out after 40 minutes".into()
            } else {
                String::from_utf8_lossy(&raw).into_owned()
            };
            let pick = regex::Regex::new(&check.pick).ok();
            let picked: Vec<String> = pick
                .filter(|_| !check.pick.is_empty())
                .map(|r| {
                    text.lines()
                        .filter(|x| r.is_match(x.trim()))
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            hold(&bad).insert(
                name,
                if picked.is_empty() {
                    last_lines(&text, 40)
                } else {
                    picked
                },
            );
        }
        Ok(())
    };
    let mut jobs = vec![];
    for repo in &ctx.project.repos {
        for check in &repo.checks {
            let mine = files.get(&repo.key);
            if !check.when.is_empty() && !mine.is_some_and(|all| all.contains(&check.when)) {
                continue;
            }
            let (name, dir) = (
                format!("{}{}", repo.side(), check.name),
                env.repo(&repo.key),
            );
            if check.first {
                run(name, check, &dir)?;
            } else {
                jobs.push((name, check, dir));
            }
        }
    }
    // Independent of each other, so they run side by side.
    jobs.reverse();
    let (jobs, failed) = (Mutex::new(jobs), Mutex::new(None));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let Some((name, check, dir)) = hold(&jobs).pop() else {
                        return;
                    };
                    if let Err(e) = run(name, check, &dir) {
                        *hold(&failed) = Some(e);
                    }
                }
            });
        }
    });
    match failed
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        Some(e) => Err(e),
        None => Ok(bad
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)),
    }
}

/// Runs one of the project's commands after a merge, in the task's folder. It acts for the user's own copy,
/// so it gets none of the variables that are for a task's. Its output and errors come together.
pub fn after_merge(ctx: &Ctx, env: &Env, line: &str) -> Res<Out> {
    /// As long as the other commands of the project may take.
    const LIMIT: Duration = Duration::from_secs(1800);
    let cmd = ctx.command(line, Path::new(&env.ws), None, DEV);
    let (p, mut pipe) = Proc::piped(cmd)?;
    hold(&ctx.running).push(p.clone());
    let timer = p.end_after(LIMIT);
    let mut raw = Vec::new();
    let began = now();
    let _ = std::io::Read::read_to_end(&mut pipe, &mut raw);
    let ok = p.wait();
    drop(timer);
    hold(&ctx.running).retain(|x| !Arc::ptr_eq(x, &p));
    let mut out = String::from_utf8_lossy(&raw).into_owned();
    if !ok && now() - began >= LIMIT.as_secs_f64() {
        out.push_str("\ntimed out after 30 minutes");
    }
    Ok(Out {
        ok,
        out,
        err: String::new(),
    })
}

/// What tells one version of a file from another: size, time of change and, on Unix, its number on the disk.
/// "" if it cannot be read.
pub fn stamp(file: &Path) -> String {
    let Ok(x) = fs::metadata(file) else {
        return String::new();
    };
    let at = x
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    let number = std::os::unix::fs::MetadataExt::ino(&x);
    #[cfg(not(unix))]
    let number = 0;
    format!("{}-{at}-{number}", x.len())
}

pub fn new_failures(now: Failures, before: &Failures) -> Failures {
    let what = |x: &str| x.split(" - ").next().unwrap_or(x).to_string();
    let mut out = Failures::new();
    for (name, lines) in now {
        let Some(old) = before.get(&name) else {
            out.insert(name, lines);
            continue;
        };
        let old: HashSet<String> = old.iter().map(|x| what(x)).collect();
        let fresh: Vec<String> = lines
            .into_iter()
            .filter(|x| !old.contains(&what(x)))
            .collect();
        if !fresh.is_empty() {
            out.insert(name, fresh);
        }
    }
    out
}

// ---- a running copy ----
/// Why a copy's services did not start.
#[derive(Debug, Clone, thiserror::Error)]
pub enum StartError {
    /// Other programs use these ports: each service's name and port, in the project's order. Never empty.
    #[error("Port {} is already in use.", .0.first().map_or(0, |x| x.1))]
    Taken(Vec<(String, u16)>),
    #[error(transparent)]
    Failed(#[from] EnvError),
}

/// A task's services. Stops only the processes it started.
pub struct Stack {
    slot: Slot,
    /// Name and address of each service that has one.
    places: Vec<(String, String)>,
    front: Option<u16>,
    procs: Mutex<Vec<Arc<Proc>>>,
}

impl std::fmt::Debug for Stack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stack")
            .field("slot", &self.slot.name)
            .finish_non_exhaustive()
    }
}

/// Whether what a build runs on is there.
pub fn ready(ctx: &Ctx, env: &Env) -> Res<()> {
    if let Some(x) = ctx.project.needs.iter().find(|x| which(x).is_none()) {
        return Err(EnvError(format!("{x} is not installed.")));
    }
    match copies(ctx, env)
        .into_iter()
        .find(|(at, own)| own.exists() && !at.exists())
    {
        Some((at, _)) => Err(EnvError(format!("{} is missing.", at.display()))),
        None => Ok(()),
    }
}

/// Whether something answers on a port of this computer.
pub fn answers(port: u16) -> bool {
    ("localhost", port).to_socket_addrs().is_ok_and(|mut all| {
        all.any(|a| TcpStream::connect_timeout(&a, Duration::from_millis(300)).is_ok())
    })
}

/// The services whose port another program uses. A program that just ended can hold its port a moment longer, so this waits up to 10 seconds.
fn taken(ctx: &Ctx, slot: Slot) -> Vec<(String, u16)> {
    let end = now() + 10.0;
    loop {
        let held: Vec<(String, u16)> = ctx
            .project
            .services
            .iter()
            .filter_map(|s| Some((s.name.clone(), s.port_in(slot)?)))
            .filter(|(_, p)| answers(*p))
            .collect();
        if held.is_empty() || now() >= end {
            return held;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

impl Stack {
    pub fn start(ctx: &Ctx, env: &Env, slot: Slot) -> Result<Stack, StartError> {
        let free = || match taken(ctx, slot) {
            held if held.is_empty() => Ok(()),
            held => Err(StartError::Taken(held)),
        };
        free()?;
        for line in &ctx.project.before_services {
            run(ctx, line, env, slot)?;
        }
        free()?; // the commands can take a while
        Stack::launch(ctx, env, slot).or_else(|e| {
            free()?; // taken in the meantime: then the code is not the reason
            Err(e.into())
        })
    }

    /// Starts the services and waits until they answer. On an error, what it started is stopped again.
    fn launch(ctx: &Ctx, env: &Env, slot: Slot) -> Res<Stack> {
        let all = &ctx.project.services;
        let port = |s: &Service| s.port_in(slot);
        let logs = Path::new(&env.ws).join("logs");
        fs::create_dir_all(&logs)?;
        let log = |s: &Service| logs.join(format!("{}-{}.log", slot.name, s.id));
        let stack = Stack {
            slot,
            places: all
                .iter()
                .filter_map(|s| Some((s.name.clone(), format!("http://localhost:{}", port(s)?))))
                .collect(),
            front: ctx.project.front().and_then(port),
            procs: Mutex::default(),
        };
        for s in all {
            let started = fs::File::create(log(s)).and_then(|out| {
                let ws = Path::new(&env.ws);
                let mut cmd = ctx.command(&s.run, ws, Some(&task_of(env)), slot);
                if !s.repo.is_empty() {
                    cmd.current_dir(env.repo(&s.repo));
                }
                cmd.stdout(out.try_clone()?).stderr(out);
                Proc::spawn(cmd)
            });
            match started {
                Ok(p) => hold(&stack.procs).push(p),
                Err(e) => {
                    stack.stop();
                    return Err(EnvError(format!("{} could not be started: {e}.", s.name)));
                }
            }
        }
        for s in all {
            let Some(p) = port(s) else { continue };
            let (url, end) = (format!("http://localhost:{p}{}", s.ready), now() + 90.0);
            loop {
                let why = if s.ready.is_empty() {
                    (!answers(p)).then(|| "nothing answers".into())
                } else {
                    let answer = http(Duration::from_secs(5)).get(&url).call();
                    answer.err().map(|e| e.to_string())
                };
                let Some(why) = why else { break };
                // worked out before `stop`, which empties the list of processes
                let failed = if let Some((gone, status)) = stack.ended(all) {
                    let what = format!("{} ended by itself ({status}).", gone.name);
                    Some(self::why(&what, &log(gone)))
                } else if now() > end {
                    let what = format!(
                        "{} did not answer within 90 seconds ({url}: {why}).",
                        s.name
                    );
                    Some(self::why(&what, &log(s)))
                } else {
                    None
                };
                if let Some(text) = failed {
                    stack.stop();
                    return Err(EnvError(text));
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        Ok(stack)
    }

    /// A service that ended by itself. One that ended badly comes first.
    fn ended<'a>(&self, all: &'a [Service]) -> Option<(&'a Service, ExitStatus)> {
        let procs = hold(&self.procs);
        let mut gone: Vec<_> = all
            .iter()
            .zip(procs.iter())
            .filter_map(|(s, p)| Some((s, p.poll()?)))
            .collect();
        gone.sort_by_key(|(_, status)| status.success());
        gone.into_iter().next()
    }
}

/// Why a start failed: the sentence `what`, the last lines of that service's log and where the logs are.
fn why(what: &str, log: &Path) -> String {
    let lines = log_lines(log, 20).unwrap_or_default().join("\n");
    let said = match tail(lines.trim_end(), 1_500) {
        "" => "It printed nothing.".into(),
        x => format!("Its last lines:\n{x}"),
    };
    let folder = log.parent().unwrap_or(log);
    format!("{what}\n{said}\nThe full logs are in {}", folder.display())
}

/// For services on this computer, so never through a proxy.
pub fn http(limit: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(limit))
        .proxy(None)
        .build()
        .into()
}

/// A running copy of the project, as the loop sees it.
pub trait Services: Send + Sync {
    /// Name and address of each service that has one.
    fn places(&self) -> Vec<(String, String)>;
    /// The port that is opened in the browser.
    fn front(&self) -> Option<u16>;
    fn stop(&self);
}

impl Services for Stack {
    fn places(&self) -> Vec<(String, String)> {
        self.places.clone()
    }
    fn front(&self) -> Option<u16> {
        self.front
    }
    fn stop(&self) {
        let procs = std::mem::take(&mut *hold(&self.procs));
        for p in &procs {
            p.kill();
        }
    }
}

/// What the project's own AI calls have cost in this copy, in dollars.
pub fn ai_spend(ctx: &Ctx, env: &Env) -> Res<f64> {
    if ctx.project.spent.is_empty() {
        return Ok(0.0);
    }
    let said = run(ctx, &ctx.project.spent, env, TEST)?;
    let x = said.lines().last().unwrap_or("").trim();
    x.parse()
        .map_err(|_| EnvError(format!("not a number: {x}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_has_the_last_lines_or_says_that_there_are_none() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("test-web.log");
        let folder = format!("The full logs are in {}", dir.path().display());
        let empty = format!("Web ended.\nIt printed nothing.\n{folder}");
        assert_eq!(why("Web ended.", &log), empty, "a log that is missing");
        fs::write(&log, "\n").unwrap();
        assert_eq!(why("Web ended.", &log), empty, "an empty log");
        fs::write(&log, "one\ntwo\n").unwrap();
        assert_eq!(
            why("Web ended.", &log),
            format!("Web ended.\nIts last lines:\none\ntwo\n{folder}")
        );
    }

    #[test]
    fn secrets_and_standing_files_are_kept_out() {
        for x in [
            ".env",
            "a/.env.production",
            "CLAUDE.md",
            "x/AGENTS.md",
            ".gitignore",
            ".claude/a",
            "logs/x",
            "k.pem",
            "d/id_rsa.pub",
            "a.sqlite",
            "graphify-out/x",
        ] {
            assert!(keep_out(x), "{x}");
        }
        for x in [
            ".env.example",
            "a/.env.example",
            "app/env.py",
            "docs/CLAUDE.md.txt",
            "app/logs/x.py",
            ".envrc",
            "keys.py",
        ] {
            assert!(!keep_out(x), "{x}");
        }
    }

    #[test]
    fn env_files_are_found_at_any_depth() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        let put = |at: &Path| {
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, "").unwrap();
        };
        let mut wanted: BTreeSet<PathBuf> = [
            ".env",
            ".env.local",
            ".env.production",
            "apps/web/.env",
            "apps/web/.env.local",
            "node_modules/x/.env",
        ]
        .iter()
        .map(|x| a.join(x))
        .collect();
        // A folder of that name is searched, not listed.
        wanted.extend([b.join(".env"), a.join("py/.env/.env.local")]);
        for x in &wanted {
            put(x);
        }
        for x in [
            ".env.example",
            "apps/web/.env.example",
            ".envrc",
            "a.txt",
            ".git/.env",
            "data/copy/.env",
        ] {
            put(&a.join(x));
        }
        let skip = a.join("data");
        let find = |starts: &[PathBuf]| env_files(starts, &skip);
        assert_eq!(find(&[a.clone(), b.clone()]), wanted);
        // a start inside another, and one that is not there
        let more = [a.join("apps"), d.path().join("none"), a.clone(), b];
        assert_eq!(find(&more), wanted);
    }

    #[test]
    fn linked_folders_are_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().to_path_buf();
        fs::write(a.join("real"), "").unwrap();
        os::link(Path::new("real"), &a.join(".env.local")).unwrap();
        os::link(&a, &a.join("round")).unwrap();
        assert_eq!(
            env_files(std::slice::from_ref(&a), &a.join("data")),
            BTreeSet::from([a.join(".env.local")])
        );
    }

    #[test]
    fn only_new_failures_count() {
        let f = |rows: &[(&str, &[&str])]| -> Failures {
            rows.iter()
                .map(|(k, v)| {
                    (
                        k.to_string(),
                        v.iter().map(std::string::ToString::to_string).collect(),
                    )
                })
                .collect()
        };
        let base = f(&[
            ("t", &["FAILED a - old text", "FAILED b"]),
            ("gone", &["x"]),
        ]);
        assert_eq!(
            new_failures(
                f(&[("t", &["FAILED a - new text", "FAILED c"]), ("u", &[])]),
                &base
            ),
            f(&[("t", &["FAILED c"]), ("u", &[])])
        );
        assert!(new_failures(f(&[("t", &["FAILED b"])]), &base).is_empty());
    }

    #[test]
    fn copied_scripts_point_to_their_own_folder() {
        assert_eq!(
            swap(b"#!/a/b/x\n/a/b", b"/a/b", b"/c").unwrap(),
            b"#!/c/x\n/c"
        );
        assert!(swap(b"nothing", b"/a/b", b"/c").is_none());
    }
}
