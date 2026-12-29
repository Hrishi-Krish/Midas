//! Committing and pushing a task from the page. A commit stays on this computer until the user pushes it. Before a push, the latest of the branch the work is meant for is merged into the task's own branch. Nothing here merges the other way, forces or opens a merge request.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::process::Command;
use std::time::Duration;

use indexmap::{IndexMap, IndexSet};
use serde::Serialize;
use serde_json::{Value, json};

use crate::envs::{keep_out, web_url};
use crate::process::{EnvError, Out, Res, capture};
use crate::re;
use crate::state::{Env, Feature, Tally, Texts};
use crate::util::{encode, head as first, tail};

/// Characters of one file's changes that the page shows.
const SHOWN: usize = 60_000;
/// Files that a message about a conflict names, so that it stays readable.
const NAMED: usize = 8;
type Extra<'a> = &'a [(&'a str, String)];

/// Like `envs::git`, but keeps warnings out of the result. File names are taken literally: [id].tsx is no pattern.
fn run(
    env: &Env,
    repo: &str,
    args: &[&str],
    extra: Extra,
    input: Option<&str>,
    limit: u64,
) -> Res<Out> {
    let mut c = Command::new("git");
    c.args([
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.quotepath=off",
        "-C",
    ])
    .arg(env.repo(repo))
    .args(args);
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        )
        .envs(extra.iter().map(|(k, v)| (k, v)));
    capture(c, input, false, Duration::from_secs(limit))
}

fn ask(env: &Env, repo: &str, args: &[&str], extra: Extra, input: Option<&str>) -> Res<String> {
    let r = run(env, repo, args, extra, input, 60)?;
    if r.ok {
        return Ok(r.out);
    }
    let why = tail(if r.err.is_empty() { &r.out } else { &r.err }.trim(), 900).to_string();
    Err(EnvError(if why.is_empty() {
        format!("git {} did not work", args[0])
    } else {
        why
    }))
}

pub fn git(env: &Env, repo: &str, args: &[&str]) -> Res<String> {
    ask(env, repo, args, &[], None)
}

pub fn head(env: &Env, repo: &str) -> Res<String> {
    Ok(git(env, repo, &["rev-parse", "HEAD"])?.trim().into())
}

/// Files with A, M or D.
type Changes = IndexMap<String, String>;

/// What is not committed, and the files that are never committed.
pub fn left(env: &Env, repo: &str) -> Res<(Changes, Vec<String>)> {
    let listed = git(
        env,
        repo,
        &["diff", "--name-status", "--no-renames", "-z", "HEAD"],
    )?;
    let x: Vec<&str> = listed.split('\0').collect();
    let mut files: BTreeMap<String, String> = x
        .chunks_exact(2)
        .map(|p| (p[1].into(), p[0].into()))
        .collect();
    for f in git(
        env,
        repo,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?
    .split('\0')
    .filter(|f| !f.is_empty())
    {
        files.insert(f.into(), "A".into());
    }
    let (never, files): (Vec<_>, Vec<_>) = files
        .into_iter()
        .filter(|(f, _)| !f.contains("node_modules"))
        .partition(|(f, _)| keep_out(f));
    Ok((
        files.into_iter().collect(),
        never.into_iter().map(|x| x.0).collect(),
    ))
}

#[derive(Clone, Debug, Serialize)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
    pub at: i64,
    pub pushed: bool,
}

/// The task's own commits, newest first, each with whether the server has it.
fn commits(env: &Env, repo: &str) -> Res<Vec<Commit>> {
    let span = format!("{}..", env.start(repo));
    let mut there = HashSet::new();
    // the server may delete the branch once it is merged
    for place in [
        format!("refs/remotes/origin/{}", env.branch),
        format!("refs/remotes/{}", env.target(repo)),
    ] {
        if run(
            env,
            repo,
            &["rev-parse", "-q", "--verify", &place],
            &[],
            None,
            60,
        )?
        .ok
        {
            there.extend(
                git(env, repo, &["rev-list", &format!("{span}{place}")])?
                    .split_whitespace()
                    .map(String::from),
            );
        }
    }
    let rows = git(
        env,
        repo,
        &[
            "log",
            "-50",
            "--first-parent",
            "--format=%H%x1f%s%x1f%ct",
            &format!("{span}HEAD"),
        ],
    )?;
    Ok(rows
        .lines()
        .filter_map(|r| {
            let mut x = r.split('\x1f');
            let (sha, subject, at) = (x.next()?, x.next()?, x.next()?);
            Some(Commit {
                sha: sha.into(),
                subject: subject.into(),
                at: at.parse().ok()?,
                pushed: there.contains(sha),
            })
        })
        .collect())
}

#[derive(Clone, Debug, Serialize)]
pub struct Repo {
    /// Files left to commit, and files left out.
    pub left: Changes,
    pub out: Vec<String>,
    pub commits: Vec<Commit>,
    pub undo: Option<String>,
    /// Where to go on GitLab.
    pub link: String,
    pub error: String,
    /// The branch this work is meant for, without its server.
    pub target: String,
    /// The newest of the task's commits is in this computer's copy of that branch.
    pub landed: bool,
}
pub type Status = IndexMap<String, Repo>;

pub fn status(f: &Feature) -> Res<Status> {
    let env = f
        .env
        .as_ref()
        .ok_or_else(|| EnvError("The task has no workspace.".into()))?;
    let mut out = Status::new();
    for repo in env.bases.keys() {
        let (files, never) = left(env, repo)?;
        let cs = commits(env, repo)?;
        let undo = cs
            .first()
            .filter(|c| !c.pushed && f.git.mine.contains(&c.sha))
            .map(|c| c.sha.clone());
        let link = match f.git.links.get(repo) {
            _ if !cs.iter().any(|c| c.pushed) => String::new(),
            Some(x) if !x.is_empty() => x.clone(),
            _ => new_request(env, repo)?,
        };
        let landed = match cs.first() {
            Some(tip) => is_in(env, repo, &tip.sha, &aim_ref(env, repo))?,
            None => false,
        };
        out.insert(
            repo.into(),
            Repo {
                left: files,
                out: never,
                commits: cs,
                undo,
                link,
                error: f.git.error.get(repo).cloned().unwrap_or_default(),
                target: aim(env, repo).into(),
                landed,
            },
        );
    }
    Ok(out)
}

/// The same in a few numbers, for the board and the dashboard.
pub fn tally(st: &Status) -> Tally {
    let count = |pushed: bool| {
        st.values()
            .flat_map(|r| &r.commits)
            .filter(|c| c.pushed == pushed)
            .count()
    };
    let (left, local) = (st.values().map(|r| r.left.len()).sum(), count(false));
    let own = || st.values().filter(|r| !r.commits.is_empty());
    let landed = if left == 0 && local == 0 && own().all(|r| r.landed) {
        // empty as well if no repo has commits
        own()
            .map(|r| r.target.as_str())
            .collect::<IndexSet<_>>()
            .into_iter()
            .map(String::from)
            .collect()
    } else {
        Vec::new()
    };
    Tally {
        left,
        local,
        pushed: count(true),
        landed,
        links: st
            .iter()
            .filter(|(_, r)| !r.link.is_empty())
            .map(|(k, r)| (k.clone(), r.link.clone()))
            .collect(),
    }
}

/// The name of the branch this work is meant for: `dev` for `origin/dev`.
fn aim<'a>(env: &'a Env, repo: &str) -> &'a str {
    let target = env.target(repo);
    target.strip_prefix("origin/").unwrap_or(target)
}

/// The full name of that branch as this computer has it, so that it is never read as the task's own.
fn aim_ref(env: &Env, repo: &str) -> String {
    let target = env.target(repo);
    let kind = if aim(env, repo) == target {
        "heads" // a branch that is only on this computer
    } else {
        "remotes"
    };
    format!("refs/{kind}/{target}")
}

/// The git server's own page for asking to merge the task's branch.
fn new_request(env: &Env, repo: &str) -> Res<String> {
    let web = web_url(&env.repo(repo))?;
    let target = aim(env, repo);
    if web.is_empty() {
        return Ok(web);
    }
    let (from, to) = (encode(&env.branch), encode(target));
    let host = web.split('/').nth(2).unwrap_or("");
    if host.contains("bitbucket") {
        return Ok(format!("{web}/pull-requests/new?source={from}&dest={to}"));
    }
    if host.contains("github") || host.contains("gitea") || host.contains("codeberg") {
        return Ok(format!("{web}/compare/{to}...{from}?expand=1"));
    }
    let q = [
        ("merge_request[source_branch]", env.branch.as_str()),
        ("merge_request[target_branch]", target),
    ]
    .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
    .join("&");
    Ok(format!("{web}/-/merge_requests/new?{q}"))
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub file: String,
    pub st: String,
    pub add: u64,
    pub del: u64,
    pub binary: bool,
    pub patch: String,
    pub cut: bool,
}

/// Turn git's three listings into one row per file.
fn split(names: &str, numbers: &str, patch: &str) -> Vec<Row> {
    let count: HashMap<&str, (&str, &str)> = numbers
        .split('\0')
        .filter_map(|n| {
            n.split_once('\t')
                .and_then(|(a, x)| x.split_once('\t').map(|(d, f)| (f, (a, d))))
        })
        .collect();
    let mut parts: HashMap<&str, String> = HashMap::new();
    let mut name = "";
    for line in patch.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            name = line.trim_end_matches('\n');
        }
        parts.entry(name).or_default().push_str(line);
    }
    let x: Vec<&str> = names.split('\0').collect();
    x.chunks_exact(2)
        .map(|p| {
            let (st, name) = (p[0], p[1]);
            let (add, gone) = count.get(name).copied().unwrap_or(("0", "0"));
            let body = parts
                .get(format!("diff --git a/{name} b/{name}").as_str())
                .map_or("", String::as_str);
            let body = re!(r"(?m)^@@")
                .find(body)
                .and_then(|m| body.get(m.start()..))
                .unwrap_or("");
            let shown = first(body, SHOWN);
            Row {
                file: name.into(),
                st: st.into(),
                add: add.parse().unwrap_or(0),
                del: gone.parse().unwrap_or(0),
                binary: add == "-",
                patch: shown.into(),
                cut: shown.len() < body.len(),
            }
        })
        .collect()
}

#[derive(Debug)]
pub struct Pending {
    pub files: Vec<Row>,
    pub out: Vec<String>,
    pub print: String,
}

/// The changes as they would be committed, new files included, and a fingerprint of them. Uses an index and object store of its own, so the repo is only read.
pub fn pending(env: &Env, repo: &str, only: Option<&[String]>) -> Res<Pending> {
    let (files, never) = left(env, repo)?;
    let files: Vec<&str> = files
        .keys()
        .filter(|f| only.is_none_or(|o| o.contains(f)))
        .map(String::as_str)
        .collect();
    let tmp = tempfile::tempdir()?;
    let t = tmp.path().to_string_lossy().into_owned();
    let objects = git(
        env,
        repo,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )?
    .trim()
    .to_string();
    let extra = [
        ("GIT_INDEX_FILE", format!("{t}/index")),
        ("GIT_OBJECT_DIRECTORY", t),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects),
    ];
    let go = |args: &[&str]| ask(env, repo, args, &extra, None);
    go(&["read-tree", "HEAD"])?;
    if !files.is_empty() {
        go(&[&["add", "-A", "--"], &files[..]].concat())?;
    }
    let diff = |more: &[&str]| {
        go(&[
            &[
                "diff",
                "--cached",
                "--no-renames",
                "--no-ext-diff",
                "--no-color",
            ],
            more,
            &["HEAD"],
        ]
        .concat())
    };
    Ok(Pending {
        files: split(
            &diff(&["--name-status", "-z"])?,
            &diff(&["--numstat", "-z"])?,
            &diff(&[])?,
        ),
        out: never,
        print: go(&["write-tree"])?.trim().into(),
    })
}

/// One of the task's commits.
pub fn shown(env: &Env, repo: &str, sha: &str) -> Res<Value> {
    if !commits(env, repo)?.iter().any(|c| c.sha == sha) {
        return Err(EnvError("That commit is not on this task's branch.".into()));
    }
    let before = format!("{sha}^");
    let diff = |more: &[&str]| {
        git(
            env,
            repo,
            &[
                &["diff", "--no-renames", "--no-ext-diff", "--no-color"],
                more,
                &[&before, sha],
            ]
            .concat(),
        )
    };
    Ok(
        json!({"files": split(&diff(&["--name-status", "-z"])?, &diff(&["--numstat", "-z"])?, &diff(&[])?), "message": message(env, repo, sha)?}),
    )
}

fn message(env: &Env, repo: &str, sha: &str) -> Res<String> {
    Ok(git(env, repo, &["log", "-1", "--format=%B", sha])?
        .trim()
        .into())
}

fn on_branch(env: &Env, repo: &str) -> Res<()> {
    if git(env, repo, &["branch", "--show-current"])?.trim() == env.branch {
        return Ok(());
    }
    Err(EnvError(format!(
        "The folder is no longer on {}. Nothing was done.",
        env.branch
    )))
}

/// Commit exactly these files as the user saw them. Returns the new commit.
pub fn commit(env: &mut Env, repo: &str, files: &[String], text: &str, seen: &str) -> Res<String> {
    on_branch(env, repo)?;
    let (now, _) = left(env, repo)?;
    if files.is_empty()
        || files.iter().any(|f| !now.contains_key(f))
        || pending(env, repo, None)?.print != seen
    {
        return Err(EnvError(
            "The files changed since you opened this. Look at them again before you commit.".into(),
        ));
    }
    env.start.get_or_insert_with(|| env.bases.clone());
    let (gone, kept): (Vec<&str>, Vec<&str>) = files
        .iter()
        .map(String::as_str)
        .partition(|f| now[*f] == "D");
    if !gone.is_empty() {
        git(
            env,
            repo,
            &[
                &["rm", "-q", "--cached", "--ignore-unmatch", "--"],
                &gone[..],
            ]
            .concat(),
        )?;
    }
    if !kept.is_empty() {
        git(env, repo, &[&["add", "--"], &kept[..]].concat())?;
    }
    let all: Vec<&str> = files.iter().map(String::as_str).collect();
    ask(
        env,
        repo,
        &[&["commit", "-q", "-F", "-", "--only", "--"], &all[..]].concat(),
        &[],
        Some(&format!("{}\n", text.trim())),
    )?;
    let sha = head(env, repo)?;
    env.bases.insert(repo.into(), sha.clone());
    Ok(sha)
}

/// Take back the last commit. Its changes stay in the files. Returns its message.
pub fn undo(env: &mut Env, repo: &str, sha: &str, mine: &[String]) -> Res<String> {
    on_branch(env, repo)?;
    let cs = commits(env, repo)?;
    let Some(last) = cs.first().filter(|c| c.sha == sha) else {
        return Err(EnvError("Only the last commit can be undone.".into()));
    };
    if head(env, repo)? != sha {
        return Err(EnvError("Only the last commit can be undone.".into()));
    }
    if last.pushed {
        return Err(EnvError(
            "This commit is already on GitLab, so it cannot be undone from here.".into(),
        ));
    }
    if !mine.iter().any(|x| x == sha) {
        return Err(EnvError(
            "This commit was not made in Midas. Undo it where you made it.".into(),
        ));
    }
    let text = message(env, repo, sha)?;
    git(env, repo, &["reset", "-q", "--mixed", &format!("{sha}~1")])?;
    env.bases.insert(repo.into(), head(env, repo)?);
    Ok(text)
}

fn is_in(env: &Env, repo: &str, older: &str, newer: &str) -> Res<bool> {
    let args = ["merge-base", "--is-ancestor", older, newer];
    Ok(run(env, repo, &args, &[], None, 60)?.ok)
}

/// The newest commit of the branch this work is meant for, fresh from the server.
fn newest(env: &Env, repo: &str) -> Res<String> {
    let name = aim(env, repo);
    let at = if name == env.target(repo) {
        name // a branch that is only on this computer
    } else {
        let r = run(env, repo, &["fetch", "-q", "origin", name], &[], None, 300)?;
        if !r.ok {
            return Err(EnvError(format!(
                "The latest {name} could not be fetched, so nothing was pushed. {}",
                tail(r.err.trim(), 600)
            )));
        }
        "FETCH_HEAD"
    };
    let commit = format!("{at}^{{commit}}");
    Ok(git(env, repo, &["rev-parse", "--verify", &commit])?
        .trim()
        .into())
}

/// Merge the latest of the branch this work is meant for into the task's branch, which the user saw at `sha`.
/// Returns the merge commit, or None if everything was in it already. If it cannot be merged, the files stay as they were.
pub fn pull(env: &mut Env, repo: &str, sha: &str) -> Res<Option<String>> {
    on_branch(env, repo)?;
    let new = newest(env, repo)?;
    if head(env, repo)? != sha {
        return Err(EnvError(
            "Something was committed in the meantime, so nothing was pushed. Look again before you push.".into(),
        ));
    }
    let merged = if is_in(env, repo, &new, "HEAD")? {
        None
    } else {
        merge(env, repo, &new)?;
        Some(head(env, repo)?)
    };
    let ours = is_in(env, repo, &env.start(repo), &new)?;
    let start = env.start.get_or_insert_with(|| env.bases.clone());
    // From here on, what came in with the merge does not count as the task's own changes.
    // A task that is built on another one keeps its start, which is not in that branch yet.
    if ours {
        start.insert(repo.into(), new);
    }
    if let Some(sha) = &merged {
        env.bases.insert(repo.into(), sha.clone());
    }
    Ok(merged)
}

fn merge(env: &Env, repo: &str, new: &str) -> Res<()> {
    let name = aim(env, repo);
    let text = format!("Merge branch '{name}' into {}", env.branch);
    let args = ["merge", "-q", "--no-ff", "-m", &text, new];
    let r = run(env, repo, &args, &[], None, 300)?;
    if r.ok {
        return Ok(());
    }
    let both = git(env, repo, &["diff", "--name-only", "--diff-filter=U"])?;
    let all: Vec<&str> = both.lines().collect();
    let mut both = all
        .iter()
        .take(NAMED)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if all.len() > NAMED {
        let _ = write!(both, " and {} more", all.len() - NAMED);
    }
    if run(
        env,
        repo,
        &["rev-parse", "-q", "--verify", "MERGE_HEAD"],
        &[],
        None,
        60,
    )?
    .ok
    {
        git(env, repo, &["merge", "--abort"])?;
    }
    let why = if !both.is_empty() {
        format!(
            "The latest {name} and this task changed the same places in {both}. Merge {} into {} in the task's folder, for example from the Terminal button, settle these files and commit. Then push again.",
            env.target(repo),
            env.branch
        )
    } else if r.err.contains("would be overwritten") {
        format!(
            "The latest {name} also changes files that are not committed here. Commit them first, then push again.\n{}",
            tail(r.err.trim(), 600)
        )
    } else {
        format!(
            "The latest {name} could not be merged in. {}",
            tail(if r.err.is_empty() { &r.out } else { &r.err }.trim(), 600)
        )
    };
    Err(EnvError(format!(
        "{why}\nNothing was pushed, and the task's files are as they were."
    )))
}

/// Send the branch up to `sha` to GitLab. Never forces. Returns the merge request's address if there already is one.
pub fn push(env: &Env, repo: &str, sha: &str) -> Res<Option<String>> {
    let r = run(
        env,
        repo,
        &[
            "push",
            "origin",
            &format!("{sha}:refs/heads/{}", env.branch),
        ],
        &[],
        None,
        300,
    )?;
    if !r.ok {
        let why = tail(r.err.trim(), 800);
        return Err(EnvError(
            if re!(r"non-fast-forward|fetch first").is_match(&r.err) {
                "GitLab has commits on this branch that are not here, so it did not accept the push. Nothing was overwritten. Bring them in first, for example from the Terminal button.".into()
            } else if why.is_empty() {
                "The push did not work.".into()
            } else {
                why.into()
            },
        ));
    }
    Ok(
        re!(r"https?://\S+/(?:-/merge_requests|pull|pull-requests)/\d+")
            .find_iter(&r.err)
            .last()
            .map(|m| m.as_str().into()),
    )
}

/// The changes as text for whoever drafts the message: every file by name, long ones cut.
pub fn digest(env: &Env, repo: &str, files: &[String]) -> Res<String> {
    const EACH: usize = 6_000;
    let mut room: usize = 50_000;
    let rows = pending(env, repo, Some(files))?.files;
    let mut out = vec!["Files:".to_string()];
    out.extend(
        rows.iter()
            .map(|x| format!("{} {} +{} -{}", x.st, x.file, x.add, x.del)),
    );
    out.extend([String::new(), "Changes:".into()]);
    for x in rows.iter().filter(|x| {
        !x.patch.is_empty() && !re!(r"(^|/)(package-lock\.json|[\w.-]+\.lock)$").is_match(&x.file)
    }) {
        if room == 0 {
            break;
        }
        let body = first(&x.patch, EACH.min(room));
        room -= body.chars().count();
        out.extend([
            format!("--- {}", x.file),
            format!(
                "{body}{}",
                if body.len() < x.patch.len() || x.cut {
                    "\n[cut]"
                } else {
                    ""
                }
            ),
        ]);
    }
    Ok(out.join("\n"))
}

/// The messages per repo from the drafter's answer.
pub fn drafts(text: &str, repos: &[String]) -> Texts {
    let marks: Vec<_> = re!(r"(?m)^=+ *([\w.-]+) *=*\s*$")
        .captures_iter(text)
        .filter_map(|m| Some((m.get(0)?.range(), m.extract::<1>().1)))
        .collect();
    let mut out = Texts::new();
    for (i, (line, [repo])) in marks.iter().enumerate() {
        let end = marks.get(i + 1).map_or(text.len(), |(next, _)| next.start);
        let body = text.get(line.end..end).unwrap_or("").trim();
        let body = re!(r"^```\w*\n|\n```$")
            .replace_all(body, "")
            .trim()
            .to_string();
        if repos.iter().any(|r| r == repo) && !body.is_empty() {
            out.insert((*repo).into(), first(&body, 4000).into());
        }
    }
    out
}
