//! Committing and pushing a task from the page. A commit stays on this computer until the user pushes it. Nothing here merges, forces or opens a merge request.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};

use crate::envs::{keep_out, web_url};
use crate::process::{EnvError, Out, Res, capture};
use crate::re;
use crate::state::{Env, Feature, Tally, Texts};
use crate::util::{encode, head as first, tail};

/// Characters of one file's changes that the page shows.
const SHOWN: usize = 60_000;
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
        out.insert(
            repo.into(),
            Repo {
                left: files,
                out: never,
                commits: cs,
                undo,
                link,
                error: f.git.error.get(repo).cloned().unwrap_or_default(),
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
    Tally {
        left: st.values().map(|r| r.left.len()).sum(),
        local: count(false),
        pushed: count(true),
        links: st
            .iter()
            .filter(|(_, r)| !r.link.is_empty())
            .map(|(k, r)| (k.clone(), r.link.clone()))
            .collect(),
    }
}

/// The git server's own page for asking to merge the task's branch.
fn new_request(env: &Env, repo: &str) -> Res<String> {
    let web = web_url(&env.repo(repo))?;
    let target = env.target(repo);
    let target = target.strip_prefix("origin/").unwrap_or(target);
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

/// What is different between two folders. Works in a repo of its own, so neither folder is touched.
pub fn between(was: &Path, now: &Path) -> Res<Vec<Row>> {
    let tmp = tempfile::tempdir()?;
    let go = |at: &Path, index: &str, args: &[&str]| -> Res<String> {
        let mut c = Command::new("git");
        c.args(["-c", "core.quotepath=off", "-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(at)
            .env("GIT_DIR", tmp.path().join("repo"))
            .env("GIT_WORK_TREE", at)
            .env("GIT_INDEX_FILE", tmp.path().join(index));
        let r = capture(c, None, false, Duration::from_secs(60))?;
        if r.ok {
            Ok(r.out)
        } else {
            Err(EnvError(r.err))
        }
    };
    go(tmp.path(), "x", &["init", "-q"])?;
    let tree = |at: &Path, index: &str| -> Res<String> {
        go(at, index, &["add", "--all", "--force", "."])?;
        Ok(go(at, index, &["write-tree"])?.trim().into())
    };
    let (a, b) = (tree(was, "a")?, tree(now, "b")?);
    let diff = |more: &[&str]| {
        let how = ["diff", "--no-renames", "--no-ext-diff", "--no-color"];
        go(now, "b", &[&how, more, &[a.as_str(), b.as_str()]].concat())
    };
    Ok(split(
        &diff(&["--name-status", "-z"])?,
        &diff(&["--numstat", "-z"])?,
        &diff(&[])?,
    ))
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
