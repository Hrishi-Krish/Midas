//! *Review and merge for me*, as a whole: the loop, a stand-in for Claude and real git against throwaway servers.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Value, json};

use common::{BACKEND, FRONTEND, OnlyGit, REPOS, Scripted, act, ctx, git, says, script, until};
use midas::config::Ctx;
use midas::project::Service;
use midas::runner::Runner;
use midas::services;
use midas::state::{Env, Feature, Land};
use midas::util::merged;
use midas::workspace::Workspace;

const F: &str = "MV2-900";
const DEV: &str = "development";

struct World {
    d: PathBuf,
    ctx: Arc<Ctx>,
    seen: Arc<Scripted>,
    ws: Arc<dyn Workspace>,
    r: Arc<Runner>,
    run: Option<JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

fn who(d: &Path) {
    for (k, v) in [
        ("user.name", "T"),
        ("user.email", "t@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(d, &["config", k, v]);
    }
}

impl World {
    fn new() -> World {
        World::with(|_| {})
    }

    /// A built task with one changed file in the backend, ready to be reviewed. Building is off until `start`.
    fn with(change: impl FnOnce(&mut Ctx)) -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let mut ctx = ctx(&d);
        change(&mut ctx);
        let (ws, mut bases) = (d.join("ws"), IndexMap::new());
        fs::create_dir(&ws).unwrap();
        for repo in REPOS {
            let bare = d.join(format!("{repo}.git"));
            let bare_name = bare.to_str().unwrap();
            git(&d, &["init", "-q", "--bare", "-b", DEV, bare_name]);
            who(&bare);
            // the user's own checkout, and the task's folder as a worktree of it
            let own = ctx.root.join(repo);
            fs::remove_dir_all(&own).unwrap();
            git(&d, &["clone", "-q", bare_name, own.to_str().unwrap()]);
            who(&own);
            git(&own, &["checkout", "-qb", DEV]);
            fs::write(own.join("a.txt"), "1\n").unwrap();
            git(&own, &["add", "."]);
            git(&own, &["commit", "-qm", "base"]);
            git(&own, &["push", "-qu", "origin", DEV]);
            let copy = ws.join(repo);
            let at = copy.to_str().unwrap();
            git(
                &own,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--no-track",
                    "-b",
                    "feat/x",
                    at,
                    DEV,
                ],
            );
            bases.insert(
                repo.to_string(),
                git(&copy, &["rev-parse", "HEAD"]).trim().to_string(),
            );
        }
        fs::write(ws.join(BACKEND).join("a.txt"), "2\n").unwrap();
        let ctx = Arc::new(ctx);
        let seen = Scripted::new(&d);
        let real: Arc<dyn Workspace> = Arc::new(OnlyGit(seen.clone()));
        let r = Runner::new(ctx.clone(), real.clone(), true).unwrap();
        let work = d.join("work").join("mv2-900");
        fs::create_dir_all(&work).unwrap();
        let mut f = Feature::new(F, "Merge me", "Must have", "**MV2-900 Merge me** text", &[]);
        (f.status, f.work) = ("built".into(), Some(work.display().to_string()));
        f.result = Some(json!({"checks": {}, "test": {"passed": 1, "failed": 0, "manual": 0}}));
        f.env = Some(Env {
            ws: ws.display().to_string(),
            branch: "feat/x".into(),
            from: REPOS
                .map(|r| (r.to_string(), format!("origin/{DEV}")))
                .into(),
            bases,
            start: None,
        });
        {
            let mut c = r.lock();
            c.s.features.insert(F.into(), f);
            c.s.order.push(F.into());
            let mut queue = Feature::new("QUEUE", "Order", "", "", &[]);
            queue.steps.insert("triage".into(), json!({}));
            c.s.triage = Some(queue);
            c.s.auto = false;
        }
        World {
            d,
            ctx,
            seen,
            ws: real,
            r,
            run: None,
            _dir: dir,
        }
    }

    fn start(&mut self) {
        let r = self.r.clone();
        self.run = Some(std::thread::spawn(move || r.run()));
        act(&self.r, json!({"action": "resume"}));
    }

    /// The program ends, and a new one reads what it saved.
    fn restart(&mut self) {
        self.end();
        self.r = Runner::new(self.ctx.clone(), self.ws.clone(), false).unwrap();
        self.start();
    }

    fn end(&mut self) {
        self.r.shutdown();
        if let Some(run) = self.run.take() {
            run.join().unwrap();
        }
    }

    fn f(&self) -> Feature {
        self.r.lock().f(F).clone()
    }
    fn land(&self) -> Land {
        self.f().land.unwrap_or_default()
    }
    fn edit(&self, f: impl FnOnce(&mut Feature)) {
        f(self.r.lock().fm(F));
    }
    fn act(&self, more: Value) -> Option<String> {
        act(&self.r, merged(json!({"feature": F}), more))
    }
    fn on(&self) -> Option<String> {
        self.act(json!({"action": "land", "on": true}))
    }
    fn off(&self) -> Option<String> {
        self.act(json!({"action": "land", "on": false}))
    }

    #[track_caller]
    fn merged(&self) {
        until(&self.r, "the merge", 30, || {
            let f = self.f();
            f.status == "merged" && !f.landing()
        });
    }

    /// Wait until it stops, and return at which step and why.
    #[track_caller]
    fn stopped(&self) -> (String, String) {
        until(&self.r, "a stop", 30, || {
            !self.f().landing() && self.land().stop.is_some()
        });
        let stop = self.land().stop.unwrap();
        (stop.step, stop.text)
    }

    fn need(&self) -> Value {
        let needs = self.r.view()["needs"].clone();
        let all = needs.as_array().unwrap();
        all.iter()
            .find(|x| x["kind"] == "land")
            .cloned()
            .unwrap_or_default()
    }

    fn bare(&self, repo: &str) -> PathBuf {
        self.d.join(format!("{repo}.git"))
    }

    /// The subjects on the server's development, newest first.
    fn server(&self, repo: &str) -> Vec<String> {
        git(&self.bare(repo), &["log", "--format=%s", DEV])
            .lines()
            .map(String::from)
            .collect()
    }

    /// (commits of the task, merge commits) on the server's development of the backend.
    fn counts(&self) -> (usize, usize) {
        let all = self.server(BACKEND);
        let task = all.iter().filter(|x| x.contains("Merge me")).count();
        let merges = all
            .iter()
            .filter(|x| x.starts_with("Merge branch 'feat/x'"))
            .count();
        (task, merges)
    }

    fn reviewers(&self) -> Vec<String> {
        let log = fs::read_to_string(self.d.join("calls.log")).unwrap_or_default();
        log.lines()
            .map(|x| serde_json::from_str::<Value>(x).unwrap()["name"].clone())
            .filter_map(|x| x.as_str().map(String::from))
            .filter(|x| x.starts_with("reviewer"))
            .collect()
    }

    fn flag(&self, name: &str) {
        fs::write(self.d.join(name), "").unwrap();
    }

    /// Someone else's work reaches the server's development.
    fn colleague(&self, file: &str, text: &str) {
        let other = self.d.join("colleague");
        let from = self.bare(BACKEND);
        let (from, to) = (from.to_str().unwrap(), other.to_str().unwrap());
        git(&self.d, &["clone", "-q", "-b", DEV, from, to]);
        who(&other);
        fs::write(other.join(file), text).unwrap();
        git(&other, &["add", "."]);
        git(&other, &["commit", "-qm", "colleague"]);
        git(&other, &["push", "-q"]);
    }

    /// The server refuses pushes to development of this repo.
    fn protect(&self, repo: &str) {
        script(
            &self.bare(repo).join("hooks/pre-receive"),
            "#!/bin/sh\nwhile read old new ref; do [ \"$ref\" = refs/heads/development ] && { echo 'protected branch' >&2; exit 1; }; done\nexit 0\n",
        );
    }

    /// Development moves on the server whenever the task's branch arrives: once, or each time.
    fn move_dev_after_push(&self, once: bool) {
        let marker = self.d.join("moved");
        let guard = if once {
            format!(
                "[ -e '{0}' ] && exit 0; : > '{0}'",
                marker.to_str().unwrap()
            )
        } else {
            String::new()
        };
        script(
            &self.bare(BACKEND).join("hooks/post-receive"),
            &format!(
                "#!/bin/sh\nread old new ref\n[ \"$ref\" = refs/heads/feat/x ] || exit 0\n{guard}\n\
                 c=$(git commit-tree 'development^{{tree}}' -p development -m \"colleague $new\")\n\
                 git update-ref refs/heads/development \"$c\"\n"
            ),
        );
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.r.shutdown();
    }
}

#[test]
fn a_built_task_with_nothing_wrong_is_merged_and_the_local_branch_follows() {
    let mut w = World::new();
    let before = w.server(FRONTEND).len();
    w.start();
    assert_eq!(w.on(), None);
    w.merged();
    assert_eq!(w.counts(), (1, 1));
    let bare = w.bare(BACKEND);
    let second = git(&bare, &["rev-parse", "development^2"]);
    assert_eq!(second, git(&bare, &["rev-parse", "feat/x"]));
    let own = w.ctx.root.join(BACKEND);
    assert_eq!(
        fs::read_to_string(own.join("a.txt")).unwrap(),
        "2\n",
        "the user's checkout has the files"
    );
    assert_eq!(
        w.server(FRONTEND).len(),
        before,
        "an unchanged repo gets no merge"
    );
    let land = w.land();
    assert!(!land.on && land.stop.is_none(), "{land:?}");
    let review = land.review.unwrap();
    assert_eq!(review.remarks[0].text, "a remark");
    assert!(review.cost > 0.0, "{review:?}");
    assert_eq!(w.reviewers(), ["reviewer-1"]);
    let told = fs::read_to_string(w.d.join("told.log")).unwrap();
    let msg = told
        .lines()
        .map(|x| serde_json::from_str::<Value>(x).unwrap()["msg"].clone())
        .filter_map(|x| x.as_str().map(String::from))
        .find(|x| x.contains("Review the changes of task"))
        .unwrap();
    for repo in REPOS {
        let at = w.d.join("ws").join(repo);
        for part in ["diff", "status --short"] {
            let command = format!("git -C '{}' {part}", at.display());
            assert!(msg.contains(&command), "{command}: {msg}");
        }
    }
}

#[test]
fn findings_stop_it_and_after_the_fix_it_is_reviewed_again_and_merged() {
    let mut w = World::new();
    w.edit(|f| {
        f.steps
            .insert("spec".into(), json!({"status": "done", "verdict": "build"}));
    });
    w.flag("must-reviewer-1");
    w.start();
    assert_eq!(w.on(), None);
    let (step, text) = w.stopped();
    assert_eq!(step, "review", "{text}");
    assert_eq!((w.f().status.as_str(), w.counts()), ("built", (0, 0)));
    let need = w.need();
    assert_eq!(need["must"][0]["text"], "a wrong number", "{need}");
    assert_eq!(w.act(json!({"action": "land", "do": "fix"})), None);
    w.merged();
    assert_eq!(w.reviewers(), ["reviewer-1", "reviewer-2"]);
    assert_eq!(w.counts().1, 1);
}

#[test]
fn files_changed_during_the_review_are_not_committed() {
    let mut w = World::new();
    fs::write(
        w.d.join("edit-reviewer-1-1"),
        json!({"mimir-backend/a.txt": "3\n"}).to_string(),
    )
    .unwrap();
    w.start();
    w.on();
    let (step, text) = w.stopped();
    assert!(
        step == "review" && text.contains("changed while"),
        "{step}: {text}"
    );
    assert_eq!(w.counts(), (0, 0));
}

#[test]
fn a_conflict_is_settled_reviewed_again_and_merged() {
    let mut w = World::new();
    w.colleague("a.txt", "theirs\n");
    let files = json!({"a.txt": "2 and theirs\n"}).to_string();
    fs::write(w.d.join("settle-1"), files).unwrap();
    w.start();
    w.on();
    w.merged();
    assert_eq!(w.counts(), (1, 1));
    let bare = w.bare(BACKEND);
    assert_eq!(git(&bare, &["show", "development:a.txt"]), "2 and theirs\n");
    assert_eq!(w.reviewers(), ["reviewer-1", "reviewer-2"]);
    assert_eq!(w.land().settled[BACKEND], "a.txt");
}

#[test]
fn settling_a_conflict_waits_until_claude_can_be_reached() {
    let mut w = World::with(|c| c.pace = 0.001);
    w.colleague("a.txt", "theirs\n");
    fs::write(w.d.join("down-settle"), "none 529").unwrap();
    let files = json!({"a.txt": "2 and theirs\n"}).to_string();
    fs::write(w.d.join("settle-3"), files).unwrap(); // failed calls count too
    w.start();
    w.on();
    w.merged();
    assert_eq!(w.counts(), (1, 1));
    assert!(w.r.lock().s.away.is_none());
}

#[test]
fn a_task_paused_while_a_conflict_is_settled_goes_on_later() {
    let mut w = World::new();
    w.colleague("a.txt", "theirs\n");
    let files = json!({"a.txt": "2 and theirs\n"}).to_string();
    fs::write(w.d.join("settle-2"), files).unwrap();
    w.flag("settle-slow");
    w.start();
    w.on();
    until(&w.r, "the agent", 30, || w.d.join("settles.log").exists());
    assert_eq!(w.act(json!({"action": "hold"})), None);
    until(&w.r, "the pause", 30, || w.f().status == "paused");
    assert!(!w.d.join("ws.merge").exists());
    let log = fs::read_to_string(w.f().work().join("logs/settler.jsonl")).unwrap();
    let ended: Vec<String> = log
        .lines()
        .filter_map(|x| serde_json::from_str::<Value>(x).ok()) // the log has empty lines
        .filter(|x| x["type"] == "autobuild")
        .filter_map(|x| x["ended"].as_str().map(String::from))
        .collect();
    assert_eq!(ended, ["paused"]);
    assert_eq!(w.act(json!({"action": "queue"})), None);
    w.merged();
    assert_eq!(w.counts(), (1, 1));
}

#[test]
fn a_conflict_nobody_can_settle_sends_nothing() {
    let mut w = World::new();
    w.colleague("a.txt", "theirs\n");
    w.start();
    w.on();
    let (step, text) = w.stopped();
    assert!(step == "update" && text.contains("a.txt"), "{step}: {text}");
    assert_eq!(w.f().status, "built");
    assert_eq!(git(&w.bare(BACKEND), &["branch", "--list", "feat/x"]), "");
}

#[test]
fn checks_that_fail_after_dev_came_in_stop_it_and_a_second_try_repeats_nothing() {
    let mut w = World::new();
    w.colleague("b.txt", "theirs\n");
    w.seen.fail("mimir-backend: lint", "bad line");
    w.start();
    w.on();
    let (step, text) = w.stopped();
    assert!(
        step == "checks" && text.contains("bad line"),
        "{step}: {text}"
    );
    assert_eq!(w.counts(), (0, 0));
    assert_eq!(w.on(), None);
    w.merged();
    assert_eq!(w.counts(), (1, 1));
    assert_eq!(w.reviewers(), ["reviewer-1"], "no second review");
}

#[test]
fn a_protected_branch_leaves_the_task_to_be_merged_by_hand() {
    let mut w = World::new();
    w.protect(BACKEND);
    w.start();
    w.on();
    let (step, text) = w.stopped();
    assert!(
        step == "merge" && text.contains("protected branch"),
        "{step}: {text}"
    );
    assert_eq!(w.f().status, "approved");
    assert_ne!(git(&w.bare(BACKEND), &["branch", "--list", "feat/x"]), "");
    let need = w.need();
    assert!(
        need["step"] == "merge" && need["links"].is_object(),
        "{need}"
    );
    assert_eq!(w.act(json!({"action": "merged"})), None);
    assert!(w.f().status == "merged" && !w.land().on);
    assert!(w.need().is_null());
}

#[test]
fn a_branch_that_moved_once_is_brought_in_again() {
    let mut w = World::new();
    w.move_dev_after_push(true);
    w.start();
    w.on();
    w.merged();
    assert_eq!(w.counts(), (1, 1));
}

#[test]
fn a_branch_that_moves_again_stops_it() {
    let mut w = World::new();
    w.move_dev_after_push(false);
    w.start();
    w.on();
    let (step, text) = w.stopped();
    assert!(
        step == "merge" && text.contains("moved again"),
        "{step}: {text}"
    );
}

#[test]
fn a_local_branch_that_is_ahead_stops_it_before_the_review() {
    let mut w = World::new();
    let own = w.ctx.root.join(BACKEND);
    git(&own, &["commit", "-qm", "mine", "--allow-empty"]);
    w.start();
    w.on();
    let (step, text) = w.stopped();
    assert!(
        step == "start" && text.contains("1 commit(s)"),
        "{step}: {text}"
    );
    assert!(w.reviewers().is_empty());
}

#[test]
fn a_second_try_after_one_of_two_repos_was_refused_does_only_the_rest() {
    let mut w = World::new();
    let copy = w.d.join("ws").join(FRONTEND);
    fs::write(copy.join("a.txt"), "2\n").unwrap();
    w.protect(FRONTEND);
    w.start();
    w.on();
    let (_, text) = w.stopped();
    assert!(
        text.contains(FRONTEND) && text.contains(&format!("{BACKEND} is in {DEV} already")),
        "{text}"
    );
    fs::remove_file(w.bare(FRONTEND).join("hooks/pre-receive")).unwrap();
    assert_eq!(w.on(), None);
    w.merged();
    assert_eq!(w.counts(), (1, 1));
    assert!(w.server(FRONTEND)[0].starts_with("Merge branch 'feat/x'"));
}

#[test]
fn a_command_that_fails_after_the_merge_can_be_run_again() {
    let mut w = World::with(|ctx| {
        Arc::make_mut(&mut ctx.project).after_merge =
            vec!["test -f '{root}/go' || { echo not yet; exit 1; }".into()];
    });
    w.start();
    w.on();
    let (step, text) = w.stopped();
    assert!(
        step == "after" && text.contains("not yet"),
        "{step}: {text}"
    );
    assert_eq!(
        (w.f().status.as_str(), w.need()["step"].clone()),
        ("merged", json!("after"))
    );
    w.flag("Mimir/go");
    assert_eq!(w.on(), None);
    w.merged();
    assert!(w.land().stop.is_none() && w.need().is_null());
}

#[test]
fn only_the_services_that_run_are_started_again() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut w = World::with(|ctx| {
        let service = |id: &str, run: String, port: Option<u16>| Service {
            id: id.into(),
            name: id.into(),
            repo: BACKEND.into(),
            run,
            port,
            ..Service::default()
        };
        // Not `-m http.server`: before it listens it looks up the host's name, which
        // takes longer than the test waits on a computer whose DNS does not answer that.
        let listen = format!(
            "exec python3 -c 'import socketserver as s; s.TCPServer.allow_reuse_address = True; s.TCPServer((\"127.0.0.1\", {port}), s.BaseRequestHandler).serve_forever()'"
        );
        Arc::make_mut(&mut ctx.project).services = vec![
            service("web", listen, Some(port)),
            service("idle", "exec sleep 30".into(), None),
        ];
    });
    let web = ["web".to_string()];
    assert!(services::control(&w.ctx, None, "start", &web).unwrap().0);
    let pid = w.ctx.data.join("run/own-web.pid");
    let before = fs::read_to_string(&pid).unwrap();
    w.start();
    w.on();
    w.merged();
    let (after, notes) = (fs::read_to_string(&pid).unwrap(), w.land().notes);
    services::control(&w.ctx, None, "stop", &web).unwrap();
    assert_ne!(before, after);
    assert!(notes.contains(&"Restarted web.".to_string()), "{notes:?}");
    assert!(!w.ctx.data.join("run/own-idle.pid").exists());
}

#[test]
fn skipping_one_that_waits_turns_it_off() {
    let w = World::new();
    w.on();
    assert_eq!(w.act(json!({"action": "skip"})), None);
    assert!(w.f().status == "built" && !w.f().landing() && !w.land().on);
}

#[test]
fn a_restart_during_the_review_goes_on_with_the_same_reviewer() {
    let mut w = World::new();
    w.flag("hang-reviewer-1");
    w.start();
    w.on();
    until(&w.r, "the reviewer", 20, || !w.reviewers().is_empty());
    until(&w.r, "its first words", 20, || {
        w.f().pending.get("review-1").is_some_and(|p| p.sent)
    });
    w.restart();
    w.merged();
    assert_eq!(w.counts(), (1, 1));
    assert!(w.reviewers().iter().all(|x| x == "reviewer-1"));
}

#[test]
fn a_restart_during_the_checks_commits_and_merges_once() {
    let mut w = World::new();
    w.colleague("b.txt", "theirs\n");
    let (reached, go) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (at, wait) = (reached.clone(), go.clone());
    *w.seen.before_checks.lock().unwrap() = Some(Box::new(move || {
        at.store(true, Ordering::Relaxed);
        while !wait.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }));
    w.start();
    w.on();
    until(&w.r, "the checks", 20, || reached.load(Ordering::Relaxed));
    w.r.shutdown();
    go.store(true, Ordering::Relaxed);
    w.restart();
    w.merged();
    assert_eq!(w.counts(), (1, 1));
    assert_eq!(w.reviewers(), ["reviewer-1"]);
}

#[test]
fn after_the_merge_began_it_cannot_be_turned_off_and_a_restart_runs_the_commands() {
    let mut w = World::with(|ctx| {
        Arc::make_mut(&mut ctx.project).after_merge =
            vec!["test -f '{root}/go' || exec sleep 60".into()];
    });
    w.start();
    w.on();
    until(&w.r, "the command", 20, || {
        w.land().step == "after" && !w.ctx.checks_running().is_empty()
    });
    says(w.off(), "The merge has begun");
    w.flag("Mimir/go");
    w.restart();
    w.merged();
    assert_eq!(w.counts(), (1, 1));
}

#[test]
fn undoing_a_delete_after_the_merge_leaves_it_merged_and_goes_on() {
    let mut w = World::with(|ctx| {
        Arc::make_mut(&mut ctx.project).after_merge =
            vec!["test -f '{root}/go' || exec sleep 60".into()];
    });
    w.start();
    w.on();
    until(&w.r, "the command", 20, || {
        w.land().step == "after" && !w.ctx.checks_running().is_empty()
    });
    w.flag("Mimir/go");
    assert_eq!(w.act(json!({"action": "delete"})), None);
    assert_eq!(w.act(json!({"action": "restore"})), None);
    w.merged();
    assert_eq!(w.counts(), (1, 1));
}

#[test]
fn it_can_be_turned_off_and_held_before_it_merges() {
    let mut w = World::new();
    // building is off, so it waits its turn
    assert_eq!(w.on(), None);
    assert_eq!(w.f().status, "ready");
    assert_eq!(w.off(), None);
    assert!(w.f().status == "built" && !w.land().on);
    w.on();
    assert_eq!(w.act(json!({"action": "hold"})), None);
    assert_eq!(w.f().status, "paused");
    w.start();
    assert_eq!(w.act(json!({"action": "queue"})), None);
    w.merged();
}

#[test]
fn a_task_with_failed_checks_is_refused() {
    let w = World::new();
    w.edit(|f| f.result = Some(json!({"checks": {"lint": ["x"]}})));
    says(w.on(), "checks fail");
    assert!(w.f().status == "built" && w.f().land.is_none());
}

#[test]
fn a_task_whose_last_step_is_marked_is_merged_when_the_choice_is_on() {
    let mut w = World::new();
    w.edit(|f| {
        (f.status, f.result) = ("paused".into(), None);
        f.steps
            .insert("spec".into(), json!({"status": "done", "verdict": "build"}));
        f.steps.insert("plan-0".into(), json!({"status": "done"}));
        f.steps
            .insert("build-0-0-BE-1".into(), json!({"status": "done"}));
    });
    assert_eq!(w.on(), None);
    assert_eq!(w.act(json!({"action": "mark", "step": "test"})), None);
    assert!(w.f().landing() && w.f().queued, "{}", w.f().status);
    w.start();
    w.merged();
}

#[test]
fn a_reviewer_out_of_budget_or_not_understood_is_replaced_by_a_new_one() {
    let mut w = World::new();
    w.flag("budget-reviewer-1");
    w.flag("garbled-reviewer-2");
    w.start();
    w.on();
    let (_, text) = w.stopped();
    assert!(text.contains("spending limit"), "{text}");
    w.on();
    until(&w.r, "the second stop", 30, || {
        w.land()
            .stop
            .is_some_and(|x| x.text.contains("could not be read"))
    });
    w.on();
    w.merged();
    assert_eq!(w.reviewers(), ["reviewer-1", "reviewer-2", "reviewer-3"]);
}

/// The task's folder here has no `deps`, as after a merge and a reopening.
#[test]
fn a_reopened_task_has_its_dependencies_for_the_checks_and_the_commands() {
    // development moved, so the checks run again
    let mut w = World::new();
    w.flag("own-deps");
    w.colleague("b.txt", "theirs\n");
    let (at, seen) = (w.d.join("ws/deps/x"), Arc::new(AtomicBool::new(false)));
    let (there, noted) = (at.clone(), seen.clone());
    *w.seen.before_checks.lock().unwrap() = Some(Box::new(move || {
        noted.store(there.exists(), Ordering::SeqCst);
    }));
    w.start();
    assert_eq!(w.on(), None);
    w.merged();
    assert!(seen.load(Ordering::SeqCst) && !at.exists());

    // nothing came in, so there are no checks, but a command runs in the task's folder
    let mut w = World::with(|ctx| {
        Arc::make_mut(&mut ctx.project).after_merge = vec!["test -f deps/x".into()];
    });
    w.flag("own-deps");
    w.start();
    assert_eq!(w.on(), None);
    w.merged();
    assert!(w.land().stop.is_none());
    assert_eq!(*w.seen.deps.lock().unwrap(), ["copied", "removed"]);
}
