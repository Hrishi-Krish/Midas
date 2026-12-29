//! Committing and pushing, against throwaway git servers on disk; and token counting. Never contacts GitLab.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use common::{BACKEND, FRONTEND, REPOS, Scripted, act, ctx, kinds, says, script, until};
use midas::config::{Ctx, Slot};
use midas::envs::{self, Failures, Files, Services};
use midas::process::Res;
use midas::runner::Runner;
use midas::saving;
use midas::state::{Env, Feature};
use midas::usage::Usage;
use midas::util::{merged, round};
use midas::workspace::Workspace;

const F: &str = "MV2-900";

fn git(d: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap()
}

/// Real git, but no database, no services and no desktop.
struct OnlyGit(Arc<Scripted>);
impl Workspace for OnlyGit {
    fn new_work_item(&self, slug: &str) -> Res<String> {
        self.0.new_work_item(slug)
    }
    fn create(&self, fid: &str, slug: &str, base: Option<&str>) -> Res<Env> {
        self.0.create(fid, slug, base)
    }
    fn adopt(&self, env: &mut Env) -> Res<()> {
        envs::adopt(env)
    }
    fn assert_untouched(&self, env: &Env) -> Res<()> {
        envs::assert_untouched(env)
    }
    fn changed(&self, env: &Env, whole: bool) -> Res<Files> {
        envs::changed(env, whole)
    }
    fn discard(&self, env: &Env) -> Res<bool> {
        self.0.discard(env)
    }
    fn slim(&self, _: &Env) {}
    fn commit(&self, env: &mut Env, message: &str) -> Res<()> {
        envs::commit(env, message)
    }
    fn checks(&self, env: &Env, c: &(dyn Fn() -> bool + Sync)) -> Res<Failures> {
        self.0.checks(env, c)
    }
    fn ready(&self, _: &Env) -> Res<()> {
        Ok(())
    }
    fn stack(&self, env: &Env, slot: Slot) -> Res<Arc<dyn Services>> {
        self.0.stack(env, slot)
    }
    fn ai_spend(&self, env: &Env) -> Res<f64> {
        self.0.ai_spend(env)
    }
    fn notify(&self, text: &str) {
        self.0.notify(text);
    }
}

struct World {
    d: PathBuf,
    be: PathBuf,
    ctx: Arc<Ctx>,
    seen: Arc<Scripted>,
    ws: Arc<dyn Workspace>,
    r: Arc<Runner>,
    _dir: tempfile::TempDir,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let (ws, mut bases) = (d.join("ws"), IndexMap::new());
        fs::create_dir(&ws).unwrap();
        for repo in REPOS {
            let bare = d.join(format!("{repo}.git"));
            git(
                &d,
                &[
                    "init",
                    "-q",
                    "--bare",
                    "-b",
                    "development",
                    bare.to_str().unwrap(),
                ],
            );
            script(
                &bare.join("hooks/post-receive"),
                &format!(
                    "#!/bin/bash\necho \"View merge request for x:\"\necho \"  https://git.example.com/m/{repo}/-/merge_requests/7\"\n"
                ),
            );
            let w = ws.join(repo);
            git(
                &d,
                &["clone", "-q", bare.to_str().unwrap(), w.to_str().unwrap()],
            );
            for (k, v) in [
                ("user.name", "T"),
                ("user.email", "t@example.com"),
                ("commit.gpgsign", "false"),
            ] {
                git(&w, &["config", k, v]);
            }
            for (f, t) in [
                ("a.txt", "1\n"),
                ("old.txt", "x\n"),
                (".gitignore", ".env\n"),
            ] {
                fs::write(w.join(f), t).unwrap();
            }
            for args in [
                &["add", "."][..],
                &["commit", "-qm", "base"],
                &["push", "-q", "origin", "HEAD:development"],
                &["fetch", "-q"],
                &["checkout", "-qb", "feat/x"],
            ] {
                git(&w, args);
            }
            bases.insert(
                repo.to_string(),
                git(&w, &["rev-parse", "HEAD"]).trim().to_string(),
            );
        }
        let be = ws.join(BACKEND);
        fs::remove_file(be.join("old.txt")).unwrap();
        for (f, t) in [
            ("a.txt", "2\n"),
            ("naïve new.py", "n\n"),
            (".env.example", "K=\n"),
            (".gitignore", ".env\nmine\n"),
        ] {
            fs::write(be.join(f), t).unwrap();
        }
        for f in [".env", "server.pem", "CLAUDE.md", ".env.production"] {
            fs::write(be.join(f), "SECRET\n").unwrap();
        }
        let mut ctx = ctx(&d);
        ctx.tools.claude = d.join("claude").display().to_string();
        let (ctx, seen) = (Arc::new(ctx), Scripted::new(&d));
        let real: Arc<dyn Workspace> = Arc::new(OnlyGit(seen.clone()));
        let r = Runner::new(ctx.clone(), real.clone(), true).unwrap();
        let mut f = Feature::new(F, "Merge me", "Must have", "**MV2-900 Merge me** text", &[]);
        (f.status, f.work) = ("built".into(), Some(d.display().to_string()));
        f.env = Some(Env {
            ws: ws.display().to_string(),
            branch: "feat/x".into(),
            from: REPOS
                .map(|r| (r.to_string(), "origin/development".to_string()))
                .into(),
            bases,
            start: None,
        });
        {
            let mut c = r.lock();
            c.s.features.insert(F.into(), f);
            c.s.order.push(F.into());
        }
        World {
            d,
            be,
            ctx,
            seen,
            ws: real,
            r,
            _dir: dir,
        }
    }
    fn f(&self) -> Feature {
        self.r.lock().f(F).clone()
    }
    fn env(&self) -> Env {
        self.f().env.unwrap()
    }
    fn edit(&self, f: impl FnOnce(&mut Feature)) {
        f(self.r.lock().fm(F));
    }
    fn bare(&self) -> PathBuf {
        self.d.join("mimir-backend.git")
    }
    fn act(&self, kind: &str, more: Value) -> Option<String> {
        act(&self.r, merged(json!({"action": kind, "feature": F}), more))
    }
    fn changes(&self) -> Value {
        self.r.changes(F)["repos"].clone()
    }
    fn files(&self) -> Vec<String> {
        self.changes()[BACKEND]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["file"].as_str().unwrap().into())
            .collect()
    }
    fn commit_seen(&self, seen: &Value, drop: &[&str], msg: &str) -> Option<String> {
        let mut repos = Map::new();
        for (r, v) in seen.as_object().unwrap() {
            let files: Vec<&Value> = v["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| &x["file"])
                .filter(|x| !drop.contains(&x.as_str().unwrap()))
                .collect();
            repos.insert(
                r.clone(),
                json!({"files": files, "print": v["print"], "message": msg}),
            );
        }
        self.act("commit", json!({"repos": repos}))
    }
    fn commit(&self, drop: &[&str], msg: &str) -> Option<String> {
        self.commit_seen(&self.changes(), drop, msg)
    }
    #[track_caller]
    fn commit_all(&self) {
        assert_eq!(self.commit(&[], "feat(x): do it"), None);
    }
    fn top(&self, repo: &str) -> String {
        git(&self.d.join("ws").join(repo), &["rev-parse", "HEAD"])
            .trim()
            .into()
    }
    fn push(&self, repos: &[&str]) -> Option<String> {
        let shas: Map<String, Value> = repos
            .iter()
            .map(|r| (r.to_string(), json!(self.top(r))))
            .collect();
        let why = self.act("push", json!({"shas": shas}));
        until(&self.r, "the push", 20, || !self.f().git.busy);
        why
    }
    /// A colleague's work reaches development while the task is being built.
    fn colleague(&self, file: &str, text: &str) {
        let other = self.d.join("colleague");
        let (from, to) = (self.bare(), other.to_str().unwrap());
        let from = from.to_str().unwrap();
        git(&self.d, &["clone", "-q", "-b", "development", from, to]);
        fs::write(other.join(file), text).unwrap();
        git(&other, &["add", "."]);
        let who = ["-c", "user.name=O", "-c", "user.email=o@example.com"];
        git(
            &other,
            &[&who[..], &["commit", "-qm", "colleague"]].concat(),
        );
        git(&other, &["push", "-q"]);
    }
    /// Someone merges `rev` into development on the server. Nothing is fetched into the task's folder.
    fn merge_on_server(&self, repo: &str, rev: &str) {
        let at = tempfile::tempdir_in(&self.d).unwrap();
        let bare = self.d.join(format!("{repo}.git"));
        let (from, to) = (bare.to_str().unwrap(), at.path().to_str().unwrap());
        git(&self.d, &["clone", "-q", "-b", "development", from, to]);
        let who = ["-c", "user.name=O", "-c", "user.email=o@example.com"];
        let merge = ["merge", "-q", "--no-ff", "--no-edit", rev];
        git(at.path(), &[&who[..], &merge].concat());
        git(at.path(), &["push", "-q"]);
    }
    fn fetch(&self, repo: &str) {
        git(&self.d.join("ws").join(repo), &["fetch", "-q"]);
    }
    /// The branches the task looks merged into, after a fresh look.
    fn landed(&self) -> Vec<String> {
        assert!(self.r.look(F).is_some(), "git could not be read");
        self.f().git.sum.unwrap().landed
    }
    /// The dashboard's entry for merging, as (looks merged, text).
    fn merge_need(&self) -> (Value, String) {
        let view = self.r.view();
        let need = view["needs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["kind"] == "merge")
            .unwrap();
        (
            need["landed"].clone(),
            need["text"].as_str().unwrap().into(),
        )
    }
    /// Commit, approve and push.
    #[track_caller]
    fn pushed(&self, repos: &[&str]) {
        self.commit_all();
        self.act("approve", json!({}));
        assert_eq!(self.push(repos), None);
    }
    /// What went to the server on the task's branch, or "" if nothing did.
    fn sent(&self) -> String {
        git(&self.bare(), &["branch", "--list", "feat/x"])
    }
    fn undo(&self) -> Option<String> {
        self.act("undo", json!({"repo": BACKEND, "sha": self.top(BACKEND)}))
    }
    fn write(&self, file: &str, text: &str) {
        fs::write(self.be.join(file), text).unwrap();
    }
    fn needs(&self) -> Vec<String> {
        kinds(&self.r.view()["needs"])
            .into_iter()
            .map(|x| x.0)
            .collect()
    }
}

fn count(d: &Path, span: &str) -> usize {
    git(d, &["rev-list", "--count", span])
        .trim()
        .parse()
        .unwrap()
}

fn add_lines(file: &Path, rows: &[Value]) {
    let mut f = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .unwrap();
    for x in rows {
        writeln!(f, "{x}").unwrap();
    }
}

#[test]
fn a_copied_conversation_is_not_counted_twice() {
    let d = tempfile::tempdir().unwrap();
    let logs = d.path().join("logs");
    fs::create_dir(&logs).unwrap();
    let rows = |s: &str, cost: f64, n: i64| {
        vec![
            json!({"type": "system", "subtype": "init", "session_id": s}),
            json!({"type": "assistant", "message": {"id": format!("{s}{n}"), "usage": {"input_tokens": 100}, "content": []}}),
            json!({"type": "result", "total_cost_usd": cost, "modelUsage": {"m": {"inputTokens": n}}, "duration_ms": 5}),
        ]
    };
    let tasks = [("T".to_string(), d.path().to_path_buf(), vec![])];
    add_lines(
        &logs.join("planner.jsonl"),
        &[
            vec![json!({"type": "autobuild", "step": "plan-0"})],
            rows("a", 8.0, 1000),
        ]
        .concat(),
    );
    let mut u = Usage::default();
    let base = u.refresh(&tasks).unwrap().session("T", "a");
    let explain = |base: Value| vec![json!({"type": "autobuild", "step": "explain", "base": base})];
    add_lines(
        &logs.join("explain-planner.jsonl"),
        &[
            explain(json!(base)),
            rows("b", 8.5, 1200),
            explain(Value::Null),
            rows("b", 8.6, 1250),
        ]
        .concat(),
    );
    let found = u.refresh(&tasks).unwrap();
    assert_eq!(
        found
            .runs
            .iter()
            .filter(|x| x.step == "explain")
            .map(|x| round(x.cost, 2))
            .collect::<Vec<_>>(),
        [0.5, 0.1]
    );
    assert_eq!(found.totals["T"].tokens, 1250);
}

#[test]
fn commit_then_push_and_mark() {
    let w = World::new();
    let v = w.changes()[BACKEND].clone();
    let row = |n: &str| {
        v["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["file"] == n)
            .unwrap()
            .clone()
    };
    let st: Vec<(String, Value)> = w
        .files()
        .iter()
        .map(|n| (n.clone(), row(n)["st"].clone()))
        .collect();
    assert_eq!(
        json!(st),
        json!([
            [".env.example", "A"],
            ["a.txt", "M"],
            ["naïve new.py", "A"],
            ["old.txt", "D"]
        ])
    );
    assert!(
        row("naïve new.py")["patch"]
            .as_str()
            .unwrap()
            .contains("+n")
            && row("old.txt")["patch"].as_str().unwrap().contains("-x")
    );
    assert_eq!(
        (&row("a.txt")["add"], &row("a.txt")["del"], &v["out"]),
        (
            &json!(1),
            &json!(1),
            &json!([".env.production", ".gitignore", "CLAUDE.md", "server.pem"])
        )
    );
    assert_eq!(git(&w.be, &["diff", "--cached", "--name-only"]), "");
    let text = "feat(x): do it\n\n# kept as written";
    assert_eq!(w.commit(&[], text), None);
    assert_eq!(git(&w.be, &["log", "-1", "--format=%B"]).trim(), text);
    assert_eq!(git(&w.bare(), &["branch", "--list", "feat/x"]), ""); // nothing left this computer
    says(w.push(&[BACKEND]), "Approve");
    w.act("approve", json!({}));
    w.r.look(F);
    assert_eq!(w.needs(), ["save"]);
    assert_eq!(w.push(&[BACKEND]), None);
    let names = git(
        &w.bare(),
        &[
            "-c",
            "core.quotepath=off",
            "diff",
            "--name-only",
            "development",
            "feat/x",
        ],
    );
    assert_eq!(
        names.lines().collect::<Vec<_>>(),
        [".env.example", "a.txt", "naïve new.py", "old.txt"]
    );
    let g = w.r.task(F)["git"]["repos"][BACKEND].clone();
    assert_eq!(
        (
            &g["link"],
            &g["commits"][0]["pushed"],
            &g["left"],
            &g["undo"]
        ),
        (
            &json!("https://git.example.com/m/mimir-backend/-/merge_requests/7"),
            &json!(true),
            &json!({}),
            &Value::Null
        )
    );
    assert_eq!(w.needs(), ["merge"]);
    assert_eq!(
        git(&w.bare(), &["rev-parse", "development"]),
        git(&w.be, &["rev-parse", "origin/development"])
    );
    let sha = w.top(BACKEND);
    let shown = w.r.shown(F, BACKEND, &sha);
    assert_eq!(
        (&shown["message"], shown["files"].as_array().unwrap().len()),
        (&json!(text), 4)
    );
    assert!(
        w.r.shown(F, BACKEND, &"0".repeat(40))["error"]
            .as_str()
            .unwrap()
            .contains("not on this task's branch")
    );
    assert_eq!(w.act("merged", json!({})), None);
    assert_eq!(w.f().status, "merged");
}

#[test]
fn only_what_was_ticked_and_seen() {
    let w = World::new();
    assert_eq!(w.commit(&["naïve new.py", "old.txt"], "x"), None);
    assert_eq!(w.files(), ["naïve new.py", "old.txt"]);
    let old = w.changes();
    w.write("naïve new.py", "sneaked in\n");
    says(w.commit_seen(&old, &[], "x"), "changed since");
    let n = count(&w.be, "origin/development..HEAD");
    for bad in ["server.pem", ".env", "../../state.json", "a.txt"] {
        says(w.act("commit", json!({"repos": {BACKEND: {"files": [bad], "print": w.changes()[BACKEND]["print"], "message": "x"}}})), "changed since");
    }
    says(w.commit(&[], "  "), "message");
    assert_eq!(count(&w.be, "origin/development..HEAD"), n);
}

#[test]
fn file_names_are_not_patterns() {
    let w = World::new();
    for n in ["[id].tsx", "i.tsx", "*.md", "b.md"] {
        w.write(n, "1\n");
    }
    assert_eq!(w.commit(&["i.tsx", "b.md"], "x"), None);
    assert_eq!(w.files(), ["b.md", "i.tsx"]);
}

#[test]
fn undo_keeps_the_work_and_agents_can_go_on() {
    let w = World::new();
    let before = w.changes()[BACKEND]["files"].clone();
    w.commit(&[], "feat: first\n\nbody");
    assert_eq!(w.undo(), None);
    let v = w.changes()[BACKEND].clone();
    assert_eq!(
        (&v["files"], &v["message"]),
        (&before, &json!("feat: first\n\nbody"))
    );
    envs::assert_untouched(&w.env()).unwrap();
    says(w.undo(), "Only the last");
    w.commit_all();
    envs::assert_untouched(&w.env()).unwrap();
    w.write("a.txt", "3\n");
    git(&w.be, &["commit", "-qam", "by hand"]);
    says(w.undo(), "not made in Midas");
    w.edit(|f| drop(f.steps.insert("spec".into(), json!({}))));
    w.act("revise", json!({"text": "more"}));
    assert_eq!((w.f().status.as_str(), w.f().round), ("ready", 1));
    envs::assert_untouched(&w.env()).unwrap();
    says(
        w.act(
            "commit",
            json!({"repos": {BACKEND: {"files": ["a.txt"], "print": "", "message": "x"}}}),
        ),
        "Agents",
    );
}

#[test]
fn no_undo_after_push_and_later_commits_join_the_branch() {
    let w = World::new();
    w.commit_all();
    w.act("approve", json!({}));
    w.push(&[BACKEND]);
    says(w.undo(), "already on GitLab");
    w.edit(|f| drop(f.steps.insert("spec".into(), json!({}))));
    w.act("revise", json!({"text": "more"}));
    w.edit(|f| f.status = "built".into());
    w.write("a.txt", "4\n");
    assert!(envs::changed(&w.env(), true).unwrap()[BACKEND].contains(&"a.txt".to_string()));
    w.commit_all();
    w.act("approve", json!({}));
    assert_eq!(w.push(&[BACKEND]), None);
    assert_eq!(count(&w.bare(), "development..feat/x"), 2);
}

#[test]
fn push_refuses_what_was_not_seen_and_never_forces() {
    let w = World::new();
    w.commit_all();
    w.act("approve", json!({}));
    says(
        w.act("push", json!({"shas": {BACKEND: "0".repeat(40)}})),
        "changed since",
    );
    w.push(&[BACKEND]);
    let other = w.d.join("other");
    git(
        &w.d,
        &[
            "clone",
            "-q",
            "-b",
            "feat/x",
            w.bare().to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    fs::write(other.join("b.txt"), "b\n").unwrap();
    git(&other, &["add", "."]);
    git(
        &other,
        &[
            "-c",
            "user.name=O",
            "-c",
            "user.email=o@example.com",
            "commit",
            "-qm",
            "colleague",
        ],
    );
    git(&other, &["push", "-q"]);
    let top = git(&w.bare(), &["rev-parse", "feat/x"]);
    w.write("a.txt", "5\n");
    w.commit_all();
    w.push(&[BACKEND]);
    assert!(w.f().git.error[BACKEND].contains("not here"));
    assert_eq!(git(&w.bare(), &["rev-parse", "feat/x"]), top);
    w.r.look(F);
    assert!(!w.f().git.error.is_empty());
    // sorted out by hand
    for args in [
        &["stash", "-qu"][..],
        &["pull", "-q", "--no-rebase", "--no-edit", "origin", "feat/x"],
        &["push", "-q", "origin", "HEAD:feat/x"],
    ] {
        git(&w.be, args);
    }
    w.r.look(F);
    let g = w.f().git;
    assert!(g.error.is_empty());
    assert_eq!(
        w.needs(),
        [if g.sum.unwrap().left == 0 {
            "merge"
        } else {
            "save"
        }]
    );
}

#[test]
fn a_push_brings_the_latest_target_branch_in_first() {
    let w = World::new();
    w.commit_all();
    w.act("approve", json!({}));
    w.colleague("theirs.txt", "t\n");
    assert_eq!(w.push(&[BACKEND]), None);
    assert!(w.f().git.error.is_empty(), "{:?}", w.f().git.error);
    assert_eq!(count(&w.bare(), "feat/x..development"), 0);
    assert_eq!(count(&w.bare(), "development..feat/x"), 2); // the task's commit and the merge
    assert!(w.be.join("theirs.txt").exists());
    assert_eq!(w.env().bases[BACKEND], w.top(BACKEND));
    // what came in is not the task's own work
    let own = envs::changed(&w.env(), true).unwrap()[BACKEND].clone();
    assert!(own.contains(&"a.txt".into()) && !own.contains(&"theirs.txt".into()));
    let sum = w.f().git.sum.unwrap();
    assert_eq!((sum.local, sum.pushed), (0, 2));
}

#[test]
fn a_conflict_stops_the_push_and_leaves_the_files_alone() {
    let w = World::new();
    w.commit(&["naïve new.py"], "feat(x): do it");
    w.act("approve", json!({}));
    let top = w.top(BACKEND);
    w.colleague("a.txt", "theirs\n");
    w.push(&[BACKEND]);
    let why = w.f().git.error[BACKEND].clone();
    assert!(
        why.contains("a.txt") && why.contains("Nothing was pushed"),
        "{why}"
    );
    assert_eq!((w.sent(), w.top(BACKEND)), (String::new(), top));
    assert_eq!(fs::read_to_string(w.be.join("a.txt")).unwrap(), "2\n");
    assert!(w.be.join("naïve new.py").exists());
    assert_eq!(git(&w.be, &["diff", "--name-only", "--diff-filter=U"]), "");
    // settled by hand, as the message says
    let merge = [
        "merge",
        "-q",
        "-X",
        "ours",
        "--no-edit",
        "origin/development",
    ];
    git(&w.be, &merge);
    assert_eq!(w.push(&[BACKEND]), None);
    assert!(w.f().git.error.is_empty(), "{:?}", w.f().git.error);
    assert_eq!(count(&w.bare(), "feat/x..development"), 0);
}

#[test]
fn uncommitted_changes_are_never_overwritten_by_the_latest_target_branch() {
    let w = World::new();
    w.commit(&["a.txt"], "feat(x): do it");
    w.act("approve", json!({}));
    w.colleague("a.txt", "theirs\n");
    w.push(&[BACKEND]);
    let why = w.f().git.error[BACKEND].clone();
    assert!(why.contains("Commit them first"), "{why}");
    assert_eq!(w.sent(), "");
    assert_eq!(fs::read_to_string(w.be.join("a.txt")).unwrap(), "2\n");
}

#[test]
fn a_task_built_on_another_keeps_its_starting_point() {
    let w = World::new();
    w.commit_all();
    let mut env = w.env();
    let other = w.top(BACKEND); // stands for the other task's commit, which development does not have
    env.start = Some([(BACKEND.to_string(), other.clone())].into());
    w.colleague("theirs.txt", "t\n");
    assert!(saving::pull(&mut env, BACKEND, &other).unwrap().is_some());
    assert_eq!(env.start(BACKEND), other);
}

#[test]
fn a_change_waits_until_the_push_is_done() {
    let w = World::new();
    w.commit_all();
    w.act("approve", json!({}));
    w.edit(|f| {
        f.steps.insert("spec".into(), json!({}));
        f.git.busy = true;
    });
    says(w.act("revise", json!({"text": "more"})), "being pushed");
    assert_eq!(w.f().status, "approved");
}

#[test]
fn merged_and_the_branch_deleted_on_gitlab() {
    let w = World::new();
    w.commit_all();
    w.act("approve", json!({}));
    w.push(&[BACKEND]);
    git(
        &w.bare(),
        &["update-ref", "refs/heads/development", "feat/x"],
    );
    git(&w.bare(), &["branch", "-D", "feat/x"]);
    git(&w.be, &["fetch", "-q", "--prune"]);
    assert_eq!(w.landed(), ["development"]); // the branch only moved forward
    let sum = w.f().git.sum.unwrap();
    assert_eq!((sum.local, sum.pushed), (0, 1));
}

#[test]
fn a_merged_task_looks_merged_only_once_fetched() {
    let w = World::new();
    w.pushed(&[BACKEND]);
    let before = (
        json!(false),
        "Pushed. Merge it on GitLab, then mark it as merged here.".to_string(),
    );
    assert!(w.landed().is_empty());
    assert_eq!(w.merge_need(), before);
    w.merge_on_server(BACKEND, "origin/feat/x");
    assert!(w.landed().is_empty(), "not fetched yet");
    assert_eq!(w.merge_need(), before);
    w.fetch(BACKEND);
    // the frontend has no commits of the task, so it does not count
    assert_eq!(w.landed(), ["development"]);
    assert_eq!(
        w.merge_need(),
        (
            json!(true),
            "Looks merged into development. Mark it as merged here, so that tasks waiting for it can start."
                .to_string()
        )
    );
    assert_eq!(w.r.task(F)["git"]["landed"], json!(["development"]));
    assert_eq!(
        w.r.view()["features"][0]["git"]["sum"]["landed"],
        json!(["development"])
    );
    assert_eq!(w.f().status, "approved");
}

#[test]
fn a_task_merged_in_part_does_not_look_merged() {
    let w = World::new();
    w.commit_all();
    w.write("a.txt", "3\n");
    w.pushed(&[BACKEND]);
    w.merge_on_server(BACKEND, "origin/feat/x~1");
    w.fetch(BACKEND);
    assert!(w.landed().is_empty());
}

#[test]
fn every_changed_repo_has_to_be_merged() {
    let w = World::new();
    fs::write(w.d.join("ws").join(FRONTEND).join("a.txt"), "3\n").unwrap();
    w.pushed(&REPOS);
    w.merge_on_server(BACKEND, "origin/feat/x");
    w.fetch(BACKEND);
    assert!(w.landed().is_empty());
    w.merge_on_server(FRONTEND, "origin/feat/x");
    w.fetch(FRONTEND);
    assert_eq!(w.landed(), ["development"]);
}

#[test]
fn new_work_takes_the_merge_hint_away() {
    let w = World::new();
    w.pushed(&[BACKEND]);
    w.merge_on_server(BACKEND, "origin/feat/x");
    w.fetch(BACKEND);
    assert_eq!(w.landed(), ["development"]);
    w.write("a.txt", "3\n");
    assert!(w.landed().is_empty());
    assert_eq!(w.needs(), ["save"]);
    w.commit_all();
    assert!(w.landed().is_empty());
    assert_eq!(w.needs(), ["save"]);
}

#[test]
fn the_target_branch_is_looked_up_as_this_computer_has_it() {
    let w = World::new();
    w.pushed(&[BACKEND]);
    let aim = |to: &str| {
        w.edit(|f| {
            let env = f.env.as_mut().unwrap();
            env.from.insert(BACKEND.into(), to.into());
        });
    };
    aim("origin/none");
    assert!(w.landed().is_empty());
    git(&w.be, &["branch", "local"]);
    aim("local");
    assert_eq!(w.landed(), ["local"]);
}

#[test]
fn one_repo_fails_then_retry() {
    let w = World::new();
    fs::write(w.d.join("ws").join(FRONTEND).join("a.txt"), "3\n").unwrap();
    w.commit_all();
    w.act("approve", json!({}));
    let (real, away) = (w.d.join("mimir-frontend.git"), w.d.join("away"));
    fs::rename(&real, &away).unwrap();
    w.push(&REPOS);
    assert_eq!(w.f().git.error.keys().collect::<Vec<_>>(), [FRONTEND]);
    until(&w.r, "the alert", 5, || w.seen.alerts().len() == 1);
    assert_eq!(w.needs(), ["push"]);
    fs::rename(&away, &real).unwrap();
    assert_eq!(w.push(&[FRONTEND]), None);
    assert!(w.f().git.error.is_empty());
    assert_eq!(w.r.view()["features"][0]["git"]["sum"]["local"], 0);
}

#[test]
fn committed_work_is_never_thrown_away() {
    let w = World::new();
    for x in ["server.pem", "CLAUDE.md", ".env.production"] {
        fs::remove_file(w.be.join(x)).unwrap();
    }
    git(&w.be, &["checkout", "-q", ".gitignore"]);
    w.commit_all();
    assert!(
        envs::changed(&w.env(), false)
            .unwrap()
            .values()
            .all(Vec::is_empty)
    );
    assert!(!envs::discard(&w.ctx, &w.env()).unwrap());
    assert!(w.be.exists());
}

#[test]
fn stopped_during_a_push() {
    let w = World::new();
    w.edit(|f| f.git.busy = true);
    w.r.lock().save();
    let g = Runner::new(w.ctx.clone(), w.ws.clone(), true)
        .unwrap()
        .lock()
        .f(F)
        .git
        .clone();
    assert!(!g.busy && g.error["push"].contains("Push again"));
}

#[test]
fn a_task_from_the_earlier_version() {
    let w = World::new();
    w.r.lock().save();
    let mut s: Value = serde_json::from_str(&fs::read_to_string(w.ctx.state()).unwrap()).unwrap();
    let f = &mut s["features"][F];
    f["mr"] = json!({"state": "open", "repos": {BACKEND: {"url": "https://g/1", "open": true}}});
    f.as_object_mut().unwrap().remove("git");
    fs::write(w.ctx.state(), s.to_string()).unwrap();
    let f = Runner::new(w.ctx.clone(), w.ws.clone(), true)
        .unwrap()
        .lock()
        .f(F)
        .clone();
    assert_eq!(
        f.git.links.into_iter().collect::<Vec<_>>(),
        [(BACKEND.to_string(), "https://g/1".to_string())]
    );
    let env = f.env.unwrap();
    assert_eq!(env.start, Some(env.bases));
}

#[test]
fn figures_saved_before_the_merge_hint_still_load() {
    let w = World::new();
    w.pushed(&[BACKEND]);
    w.merge_on_server(BACKEND, "origin/feat/x");
    w.fetch(BACKEND);
    assert_eq!(w.landed(), ["development"]);
    w.r.lock().save();
    let mut s: Value = serde_json::from_str(&fs::read_to_string(w.ctx.state()).unwrap()).unwrap();
    let sum = s["features"][F]["git"]["sum"].as_object_mut().unwrap();
    assert!(sum.remove("landed").is_some());
    fs::write(w.ctx.state(), s.to_string()).unwrap();
    let r = Runner::new(w.ctx.clone(), w.ws.clone(), true).unwrap();
    assert!(r.lock().f(F).landed().is_empty());
    r.look(F);
    assert_eq!(r.lock().f(F).landed(), ["development"]);
}

#[test]
fn drafts() {
    let w = World::new();
    let d = saving::drafts(
        "Here you go\n=== mimir-backend\nfeat(a): b\n\nbody\n=== mimir-frontend ===\n```\nfix(c): d\n```\n",
        &REPOS.map(String::from),
    );
    assert_eq!(
        json!(d),
        json!({BACKEND: "feat(a): b\n\nbody", FRONTEND: "fix(c): d"})
    );
    w.write("package-lock.json", &"noise\n".repeat(9));
    w.write("long.txt", &"y".repeat(9000));
    let t = saving::digest(
        &w.env(),
        BACKEND,
        &["package-lock.json", "long.txt", "server.pem"].map(String::from),
    )
    .unwrap();
    assert!(
        t.contains("package-lock.json +9")
            && !t.contains("noise")
            && !t.contains("SECRET")
            && t.len() < 7000
    );
    let answer = json!({"type": "result", "is_error": false, "total_cost_usd": 0.01, "result": "=== mimir-backend\nfeat(x): drafted"});
    script(
        &w.d.join("claude"),
        &format!(
            "#!/bin/sh\nread -r x; printf '%s' \"$x\" > '{}/asked'\nprintf '%s\\n' '{answer}'\n",
            w.d.display()
        ),
    );
    assert_eq!(w.act("draft", json!({"repos": {BACKEND: ["a.txt"]}})), None);
    until(&w.r, "the draft", 10, || {
        w.f().git.draft.is_some_and(|d| d.state != "working")
    });
    let f = w.f();
    assert_eq!(
        (json!(f.git.draft.unwrap().text), f.spent),
        (json!({BACKEND: "feat(x): drafted"}), 0.01)
    );
    let asked: Value =
        serde_json::from_str(&fs::read_to_string(w.d.join("asked")).unwrap()).unwrap();
    assert!(
        !asked["message"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("naïve")
    );
}

#[test]
fn web_address() {
    let w = World::new();
    for (remote, web) in [
        (
            "git@git.example.com:nxt/m/b.git",
            "https://git.example.com/nxt/m/b",
        ),
        (
            "ssh://git@git.example.com:2222/m/b.git",
            "https://git.example.com/m/b",
        ),
        ("/srv/b.git", ""),
    ] {
        git(&w.be, &["remote", "set-url", "origin", remote]);
        assert_eq!(envs::web_url(&w.be).unwrap(), web);
    }
}

#[test]
fn tokens_are_counted_once() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("logs")).unwrap();
    let p = d.path().join("logs/tester.jsonl");
    let init = |s: &str| json!({"type": "system", "subtype": "init", "session_id": s});
    let said = |i: &str, n: i64| json!({"type": "assistant", "message": {"id": i, "usage": {"input_tokens": n, "output_tokens": 1}, "content": []}});
    let res = |n: i64, out: i64, c: f64| json!({"type": "result", "is_error": false, "total_cost_usd": c, "duration_ms": 1000, "modelUsage": {"m": {"inputTokens": n, "outputTokens": out}}});
    let mark = |k: &str| json!({"type": "autobuild", "step": k});
    let mut u = Usage::default();
    let tasks = [("T".to_string(), d.path().to_path_buf(), vec![])];
    let mut go = || {
        let found = u.refresh(&tasks).unwrap();
        (
            found
                .runs
                .iter()
                .map(|x| (x.step.clone(), x.tok.fresh, x.tok.out, round(x.cost, 2)))
                .collect::<Vec<_>>(),
            found.totals["T"],
        )
    };
    let row = |s: &str, a, b, c| (s.to_string(), a, b, c);
    add_lines(
        &p,
        &[
            mark("test-0-0"),
            init("a"),
            said("1", 10),
            said("1", 10),
            res(10, 5, 0.1),
            mark("test-0-1"),
            init("a"),
            said("2", 20),
        ],
    );
    assert_eq!(go().0, [row("test", 10, 5, 0.1), row("retest", 20, 1, 0.0)]); // the second is still running
    add_lines(
        &p,
        &[
            mark("test-0-1"),
            init("a"),
            said("3", 30),
            res(60, 40, 0.4),
            mark("test-0-2"),
            init("b"),
            res(7, 7, 0.05),
        ],
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&p)
        .unwrap()
        .write_all(b"{\"half")
        .unwrap();
    let (rows, total) = go();
    assert_eq!(
        rows,
        [
            row("test", 10, 5, 0.1),
            row("retest", 20, 1, 0.0),
            row("retest", 30, 34, 0.3),
            row("retest", 7, 7, 0.05)
        ]
    );
    assert_eq!((total.tok.fresh, round(total.cost, 6)), (67, 0.45));
}
