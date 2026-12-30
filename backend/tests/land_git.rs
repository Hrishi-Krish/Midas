//! The git steps of *Review and merge for me*, against a throwaway server on disk: merging a task's branch into its
//! target, bringing the user's own copy along, and the commands after a merge.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;

use common::{ctx, git, script};
use midas::envs;
use midas::saving::{self, Landed, Pulled};
use midas::state::Env;

const APP: &str = "app";
const DEV: &str = "development";
const SERVER: &str = "the git server";

/// One repo: the server, the user's checkout on the target branch, and a task's folder with a branch of its own.
struct World {
    d: PathBuf,
    own: PathBuf,
    task: PathBuf,
    env: Env,
    _dir: tempfile::TempDir,
}

fn settle(repo: &Path) {
    for (k, v) in [
        ("user.name", "T"),
        ("user.email", "t@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(repo, &["config", k, v]);
    }
}

fn commit(repo: &Path, file: &str, text: &str) -> String {
    fs::write(repo.join(file), text).unwrap();
    git(repo, &["add", file]);
    git(repo, &["commit", "-qm", file]);
    at(repo, "HEAD")
}

fn at(repo: &Path, name: &str) -> String {
    git(repo, &["rev-parse", name]).trim().into()
}

fn read(dir: &Path, file: &str) -> String {
    fs::read_to_string(dir.join(file)).unwrap_or_default()
}

impl World {
    /// `server`: whether the target branch is the server's, or a local one.
    fn new(server: bool) -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let (bare, own, ws) = (d.join("app.git"), d.join("own"), d.join("ws"));
        let to = |p: &Path| p.display().to_string();
        git(&d, &["init", "-q", "--bare", "-b", DEV, &to(&bare)]);
        git(&d, &["clone", "-q", &to(&bare), &to(&own)]);
        settle(&own);
        git(&own, &["checkout", "-qb", DEV]);
        commit(&own, "a.txt", "1\n");
        git(&own, &["push", "-q", "origin", DEV]);
        let target = if server {
            format!("origin/{DEV}")
        } else {
            DEV.into()
        };
        let task = ws.join(APP);
        let add = ["worktree", "add", "-q", "--no-track", "-b", "feat/x"];
        git(&own, &[&add[..], &[&to(&task), &target]].concat());
        let bases: IndexMap<String, String> = [(APP.to_string(), at(&task, "HEAD"))].into();
        let env = Env {
            ws: to(&ws),
            branch: "feat/x".into(),
            from: [(APP.to_string(), target)].into(),
            bases,
            start: None,
        };
        World {
            d,
            own,
            task,
            env,
            _dir: dir,
        }
    }
    fn bare(&self) -> PathBuf {
        self.d.join("app.git")
    }
    /// The server's target branch.
    fn served(&self) -> String {
        at(&self.bare(), DEV)
    }
    /// The task's work, committed on its branch.
    fn work(&self) -> String {
        commit(&self.task, "new.txt", "n\n")
    }
    /// A colleague's commit reaches the server.
    fn colleague(&self, file: &str) -> String {
        let other = self.d.join("other");
        if !other.exists() {
            let (from, to) = (self.bare(), other.display().to_string());
            git(&self.d, &["clone", "-q", &from.display().to_string(), &to]);
            settle(&other);
        }
        git(&other, &["pull", "-q"]);
        let sha = commit(&other, file, "theirs\n");
        git(&other, &["push", "-q"]);
        sha
    }
    fn land(&self, sha: &str) -> Landed {
        saving::land(&self.env, APP, sha).unwrap()
    }
    fn merged(&self, sha: &str) -> String {
        match self.land(sha) {
            Landed::In(x) => x,
            x => panic!("not merged: {x:?}"),
        }
    }
    fn forward(&self, to: &str) -> saving::Local {
        saving::forward(&self.env, APP, &self.own, to).unwrap()
    }
    /// The task's work is merged on the server, and the user's checkout knows nothing of it yet.
    fn landed(&self) -> String {
        let sha = self.work();
        saving::push(&self.env, APP, &sha, SERVER).unwrap();
        self.merged(&sha)
    }
}

#[test]
fn a_merge_commit_has_the_target_first_and_the_files_of_the_task() {
    let w = World::new(true);
    let (old, sha) = (w.served(), w.work());
    saving::push(&w.env, APP, &sha, SERVER).unwrap();
    assert_eq!(saving::landed(&w.env, APP, &sha).unwrap(), None);

    let merge = w.merged(&sha);

    assert_eq!(w.served(), merge);
    assert_eq!(at(&w.bare(), &format!("{merge}^1")), old);
    assert_eq!(at(&w.bare(), &format!("{merge}^2")), sha);
    let tree = saving::tree(&w.env, APP, &sha).unwrap();
    assert_eq!(saving::tree(&w.env, APP, &merge).unwrap(), tree);
    let said = git(&w.bare(), &["log", "-1", "--format=%s", &merge]);
    assert_eq!(said.trim(), "Merge branch 'feat/x' into development");
    assert_eq!(w.merged(&sha), merge, "a second time adds nothing");
    assert_eq!(w.served(), merge);
    assert_eq!(saving::landed(&w.env, APP, &sha).unwrap(), Some(merge));
}

#[test]
fn nothing_is_pushed_if_the_target_has_moved() {
    let w = World::new(true);
    let sha = w.work();
    let theirs = w.colleague("theirs.txt");

    assert_eq!(w.land(&sha), Landed::Moved);

    assert_eq!(w.served(), theirs);
}

#[test]
fn a_server_that_refuses_the_target_is_quoted() {
    let w = World::new(true);
    let (old, sha) = (w.served(), w.work());
    script(
        &w.bare().join("hooks/pre-receive"),
        "#!/bin/sh\nwhile read a b ref; do case $ref in */development) echo 'this branch is protected'; exit 1;; esac; done\n",
    );
    saving::push(&w.env, APP, &sha, SERVER).unwrap();

    let went = w.land(&sha);

    assert!(
        matches!(&went, Landed::Refused(why) if why.contains("this branch is protected")),
        "{went:?}"
    );
    assert_eq!(w.served(), old);
}

#[test]
fn a_repo_the_task_did_not_change_gets_no_merge_commit() {
    let mut w = World::new(true);
    let theirs = w.colleague("theirs.txt");
    let sha = at(&w.task, "HEAD");

    let Pulled::Merged(pulled) = saving::pull(&mut w.env, APP, &sha).unwrap() else {
        panic!("nothing was merged");
    };

    assert_eq!(pulled, theirs, "moved forward without a commit");
    assert_eq!(w.merged(&pulled), theirs);
    assert_eq!(w.served(), theirs);
}

#[test]
fn without_a_server_the_checkout_of_the_target_gets_the_files() {
    let w = World::new(false);
    let (old, sha) = (at(&w.own, DEV), w.work());
    fs::write(w.own.join("mine.txt"), "keep\n").unwrap();

    let merge = w.merged(&sha);

    assert_eq!(at(&w.own, DEV), merge);
    assert_eq!(at(&w.own, &format!("{merge}^1")), old);
    assert_eq!(at(&w.own, &format!("{merge}^2")), sha);
    assert_eq!(read(&w.own, "new.txt"), "n\n");
    assert_eq!(read(&w.own, "mine.txt"), "keep\n");
    assert_eq!(
        w.forward(&merge),
        saving::Local {
            files: true,
            note: None
        }
    );
}

#[test]
fn without_a_server_changes_in_the_way_stop_the_merge() {
    let w = World::new(false);
    let (old, sha) = (at(&w.own, DEV), w.work());
    fs::write(w.own.join("new.txt"), "mine\n").unwrap();

    let went = w.land(&sha);

    assert!(matches!(went, Landed::Refused(_)), "{went:?}");
    assert_eq!(at(&w.own, DEV), old);
    assert_eq!(read(&w.own, "new.txt"), "mine\n");
}

#[test]
fn without_a_server_a_target_that_is_not_checked_out_moves_and_the_user_is_told() {
    let w = World::new(false);
    let sha = w.work();
    git(&w.own, &["checkout", "-qb", "feature/y"]);

    let merge = w.merged(&sha);
    let local = w.forward(&merge);

    assert_eq!(at(&w.own, DEV), merge);
    assert!(!w.own.join("new.txt").exists());
    assert!(!local.files);
    assert_eq!(
        local.note.as_deref(),
        Some("Your checkout of app is on feature/y, so its files were not updated.")
    );
}

#[test]
fn a_clean_checkout_of_the_target_is_brought_forward_and_keeps_what_is_not_committed() {
    let w = World::new(true);
    let merge = w.landed();
    fs::write(w.own.join("mine.txt"), "keep\n").unwrap();

    let local = w.forward(&merge);

    assert_eq!(
        local,
        saving::Local {
            files: true,
            note: None
        }
    );
    assert_eq!(at(&w.own, "HEAD"), merge);
    assert_eq!(read(&w.own, "new.txt"), "n\n");
    assert_eq!(read(&w.own, "mine.txt"), "keep\n");
    assert_eq!(w.forward(&merge), local, "a second time changes nothing");
}

#[test]
fn a_checkout_with_changes_in_the_way_is_left_as_it_was() {
    let w = World::new(true);
    let old = at(&w.own, "HEAD");
    let merge = w.landed();
    fs::write(w.own.join("new.txt"), "mine\n").unwrap();

    let local = w.forward(&merge);

    assert!(!local.files);
    assert_eq!(
        local.note.as_deref(),
        Some("Your checkout of app has changes in the way, so it was not updated.")
    );
    assert_eq!(at(&w.own, "HEAD"), old);
    assert_eq!(read(&w.own, "new.txt"), "mine\n");
}

#[test]
fn on_another_branch_only_the_local_target_branch_moves() {
    let w = World::new(true);
    git(&w.own, &["checkout", "-qb", "feature/y"]);
    let old = at(&w.own, "HEAD");
    let merge = w.landed();

    let local = w.forward(&merge);

    assert_eq!(at(&w.own, DEV), merge);
    assert_eq!(at(&w.own, "HEAD"), old);
    assert!(!local.files);
    assert_eq!(
        local.note.as_deref(),
        Some("Your checkout of app is on feature/y, so its files were not updated.")
    );
}

#[test]
fn a_target_checked_out_in_another_folder_is_left_there() {
    let w = World::new(true);
    git(&w.own, &["checkout", "-qb", "feature/y"]);
    let other = w.d.join("second");
    git(
        &w.own,
        &["worktree", "add", "-q", &other.display().to_string(), DEV],
    );
    let old = at(&w.own, DEV);
    let merge = w.landed();

    let local = w.forward(&merge);

    assert_eq!(at(&other, "HEAD"), old);
    assert_eq!(
        local.note.as_deref(),
        Some("Your development in app is checked out in another folder, so it was not updated.")
    );
}

#[test]
fn a_target_with_commits_of_its_own_stays() {
    let w = World::new(true);
    let mine = commit(&w.own, "mine.txt", "m\n");
    let merge = w.landed();

    let local = w.forward(&merge);

    assert_eq!(at(&w.own, "HEAD"), mine);
    assert_eq!(
        local.note.as_deref(),
        Some("Your development in app has commits of its own, so it was not updated.")
    );
}

#[test]
fn without_a_local_target_branch_there_is_nothing_to_bring_forward() {
    let w = World::new(true);
    git(&w.own, &["checkout", "-qb", "feature/y"]);
    git(&w.own, &["branch", "-qD", DEV]);
    let merge = w.landed();

    assert_eq!(
        w.forward(&merge),
        saving::Local {
            files: false,
            note: None
        }
    );
    assert_eq!(saving::ahead(&w.env, APP).unwrap(), 0);
}

#[test]
fn commits_that_the_server_lacks_are_counted() {
    let w = World::new(true);
    w.colleague("theirs.txt");
    assert_eq!(
        saving::ahead(&w.env, APP).unwrap(),
        0,
        "behind is not ahead"
    );

    commit(&w.own, "mine.txt", "m\n");

    assert_eq!(saving::ahead(&w.env, APP).unwrap(), 1);
    assert!(saving::remote(&w.env, APP));
}

#[test]
fn without_a_server_nothing_is_ahead() {
    let w = World::new(false);
    commit(&w.own, "mine.txt", "m\n");

    assert!(!saving::remote(&w.env, APP));
    assert_eq!(saving::ahead(&w.env, APP).unwrap(), 0);
}

#[test]
fn a_command_after_a_merge_runs_in_the_tasks_folder_as_the_user() {
    let w = World::new(true);
    let mut ctx = ctx(&w.d);
    Arc::make_mut(&mut ctx.project)
        .env
        .insert("ONLY_FOR_TASKS".into(), "set".into());

    let done = envs::after_merge(
        &ctx,
        &w.env,
        "pwd; echo \"task=[$MIDAS_TASK] slot=$MIDAS_SLOT env=[$ONLY_FOR_TASKS]\"",
    )
    .unwrap();
    let failed = envs::after_merge(&ctx, &w.env, "echo broken >&2; exit 3").unwrap();

    assert!(done.ok, "{done:?}");
    assert_eq!(done.out, format!("{}\ntask=[] slot=dev env=[]\n", w.env.ws));
    assert!(!failed.ok && failed.out.contains("broken"), "{failed:?}");
    assert!(ctx.checks_running().is_empty());
}

#[test]
fn a_replaced_program_has_another_stamp() {
    let d = tempfile::tempdir().unwrap();
    let (program, new) = (d.path().join("midas"), d.path().join("midas.new"));
    fs::write(&program, "one").unwrap();
    let before = envs::stamp(&program);
    assert_eq!(envs::stamp(&program), before);

    fs::write(&new, "two").unwrap();
    fs::rename(&new, &program).unwrap();

    assert_ne!(envs::stamp(&program), before);
    assert_eq!(envs::stamp(&new), "");
}
