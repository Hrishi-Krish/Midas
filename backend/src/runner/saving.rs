//! Committing, undoing, pushing (with the latest of the target branch merged in first) and drafting messages, from the page.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tracing::warn;

use super::agents::{begin, claude, follow};
use super::choose::Refused;
use super::settle::For;
use super::{Core, Go, Halt, Held, PUSH, Runner, end_all};
use crate::panel;
use crate::process::Proc;
use crate::saving::{self, Pulled, Status};
use crate::state::{Draft, Env, Feature, Stop, Texts};
use crate::util::{field, head, now, number, strings, tail, truthy};

/// Why a draft failed when the AI's answer held no usable message.
const UNREADABLE: &str = "The AI answered, but not in a form Midas can use. Press Draft with AI to try again, or write the message yourself.";
/// Why a draft failed when no answer came, or a blank one.
const NO_ANSWER: &str = "The AI ended without an answer. Press Draft with AI to try again, or write the message yourself.";

/// A message to start from when nobody drafts one.
pub(super) fn plain(f: &Feature, repo: &str, st: &Status) -> String {
    f.git
        .msg
        .get(repo)
        .filter(|x| !x.is_empty())
        .cloned()
        .unwrap_or_else(|| {
            let kind = if f.is(&["built", "approved"]) || f.landing() {
                "feat"
            } else {
                "wip"
            };
            format!(
                "{kind}: {}{} ({})",
                if st[repo].commits.is_empty() {
                    ""
                } else {
                    "update "
                },
                f.title,
                f.id
            )
        })
}

impl Core {
    /// Why the task cannot be committed (or pushed) now, or "" if it can.
    pub(super) fn busy_git(&self, fid: &str, push: bool) -> &'static str {
        let f = self.f(fid);
        if !f.here() {
            "This task was not built here, so there is nothing to commit."
        } else if f.git.busy {
            "It is being pushed. Wait a moment."
        } else if self.current.as_deref() == Some(fid) || f.is(&["building", "ready", "waiting"]) {
            "Agents are working on this task, or about to. Pause it first."
        } else if push && f.status != "approved" {
            "Approve the task first. Only approved work is pushed."
        } else if f.is(&["built", "approved", "failed", "paused", "skipped"]) {
            ""
        } else {
            "There is nothing to commit in this task now."
        }
    }

    fn refuse_git(&self, fid: &str, push: bool) -> Refused {
        Some(self.busy_git(fid, push))
            .filter(|x| !x.is_empty())
            .map(String::from)
    }

    /// The user no longer wants to wait for the conflict of a push to be settled.
    pub(super) fn stop_push(&mut self, fid: &str) -> Refused {
        let f = self.fm(fid);
        if !f.git.busy || f.git.since.is_none() || f.landing() {
            return Some("There is nothing to stop now.".into());
        }
        f.skip = Some(PUSH.into());
        let mut procs: Vec<_> = self
            .procs
            .iter()
            .filter(|(k, _)| k.0 == fid)
            .map(|x| x.1.clone())
            .collect();
        if self.current.is_none() {
            procs.extend(self.ctx.checks_running()); // otherwise they may be those of another task
        }
        std::thread::spawn(move || end_all(procs));
        None
    }

    /// A push has ended, and *Review and merge for me* may have waited for it.
    fn land_after_push(&mut self, fid: &str, stopped: bool) {
        let f = self.fm(fid);
        let error = f.git.error.values().next().cloned();
        let ready = f.is(&["built", "approved"]);
        let Some(land) = f
            .land
            .as_mut()
            .filter(|x| ready && x.on && !x.going && x.stop.is_none())
        else {
            return;
        };
        if stopped {
            land.on = false;
        } else if let Some(text) = error {
            land.stop = Some(Stop {
                step: "update".into(),
                text,
                at: now(),
            });
        } else {
            self.begin_land(fid);
        }
    }

    /// Take over what git said about a task. Refreshes the figures on the board.
    fn seen(&mut self, fid: &str, mut st: Status) -> Status {
        let g = &mut self.fm(fid).git;
        g.sum = Some(saving::tally(&st));
        if !g.busy {
            // a push that failed here may have been finished in a terminal
            let waiting: Vec<String> = st
                .iter()
                .filter(|(_, x)| x.commits.iter().any(|c| !c.pushed))
                .map(|x| x.0.clone())
                .collect();
            g.error
                .retain(|k, _| waiting.contains(k) || k == "push" && !waiting.is_empty());
            st.iter_mut()
                .filter(|(k, _)| !g.error.contains_key(*k))
                .for_each(|(_, x)| x.error.clear());
        }
        st
    }

    /// Where the task's work stands in git, while the lock is held.
    fn look(&mut self, fid: &str) {
        match saving::status(self.f(fid)) {
            Ok(st) => drop(self.seen(fid, st)),
            Err(e) => warn!(task = fid, error = %e, "git status failed"),
        }
    }

    /// Commit what the user ticked, with the text they saw. Stays on this computer.
    pub(super) fn commit(&mut self, fid: &str, repos: &Value) -> Refused {
        if let Some(why) = self.refuse_git(fid, false) {
            return Some(why);
        }
        let none = Map::new();
        let repos: Vec<(&String, &Value)> = repos
            .as_object()
            .unwrap_or(&none)
            .iter()
            .filter(|(r, x)| self.ctx.project.has(r) && truthy(x.get("files")))
            .collect();
        if repos.is_empty() {
            return Some("Tick at least one file.".into());
        }
        if repos
            .iter()
            .any(|(_, x)| field(x, "message").trim().is_empty())
        {
            return Some("Write a message first.".into());
        }
        let (mut done, mut bad): (Vec<&str>, Vec<String>) = (vec![], vec![]);
        for (repo, x) in repos {
            let f = self.fm(fid);
            let Some(env) = f.env.as_mut() else { continue };
            match saving::commit(
                env,
                repo,
                &strings(x, "files"),
                &field(x, "message"),
                &field(x, "print"),
            ) {
                Ok(sha) => {
                    f.git.mine.push(sha);
                    f.git.msg.shift_remove(repo);
                    done.push(repo);
                }
                Err(e) => bad.push(format!("{repo}: {e}")),
            }
        }
        let names = done.join(" and ");
        if !done.is_empty() {
            let g = &mut self.fm(fid).git;
            (g.at, g.draft) = (Some(now()), None);
            self.event(&format!("{fid}: you committed the changes in {names}"));
        }
        self.look(fid);
        let first = if !done.is_empty() && !bad.is_empty() {
            format!("{names} is committed. ")
        } else {
            String::new()
        };
        Some(first + &bad.join(" ")).filter(|x| !x.is_empty())
    }

    pub(super) fn undo(&mut self, fid: &str, repo: &str, sha: &str) -> Refused {
        if let Some(why) = self.refuse_git(fid, false) {
            return Some(why);
        }
        if !self.ctx.project.has(repo) {
            return Some("That is not possible right now.".into());
        }
        let server = self.ctx.project.server_name();
        let f = self.fm(fid);
        let env = f.env.as_mut()?;
        match saving::undo(env, repo, sha, &f.git.mine, server) {
            Ok(text) => f.git.msg.insert(repo.into(), text),
            Err(e) => return Some(e.0),
        };
        f.git.mine.retain(|x| x != sha);
        f.git.error.shift_remove(repo);
        self.event(&format!(
            "{fid}: you undid the last commit in {repo}. Its changes are still there"
        ));
        self.look(fid);
        None
    }
}

impl Runner {
    /// Where the task's work stands in git. Also refreshes the figures on the board.
    pub fn look(&self, fid: &str) -> Option<Status> {
        match saving::status(&self.read(fid, Clone::clone)) {
            Ok(st) => Some(self.lock().seen(fid, st)),
            Err(e) => {
                warn!(task = fid, error = %e, "git status failed");
                None
            }
        }
    }

    /// What the commit window shows.
    pub fn changes(&self, fid: &str) -> Value {
        let (why, f) = {
            let c = self.lock();
            (c.busy_git(fid, false), c.f(fid).clone())
        };
        if !why.is_empty() {
            return json!({"error": why});
        }
        let look = || -> crate::process::Res<Value> {
            let (st, mut repos) = (saving::status(&f)?, Map::new());
            let Some(env) = &f.env else {
                return Ok(Value::Null);
            };
            for (r, _) in st
                .iter()
                .filter(|(_, x)| !x.left.is_empty() || !x.out.is_empty())
            {
                let p = saving::pending(env, r, None)?;
                repos.insert(r.clone(), json!({"files": p.files, "out": p.out, "print": p.print, "message": plain(&f, r, &st)}));
            }
            Ok(json!({"repos": repos, "branch": env.branch}))
        };
        look().unwrap_or_else(|e| json!({"error": tail(&e.0, 600)}))
    }

    /// Send the commits the user confirmed to the task's branch on the git server, after merging in the latest of the branch they are meant for.
    pub(super) fn push(self: &Arc<Self>, c: &mut Held, fid: &str, shas: &Value) -> Refused {
        if let Some(why) = c.refuse_git(fid, true) {
            return Some(why);
        }
        let mut env = c.f(fid).env.clone()?;
        let shas: Vec<(String, String)> = shas
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), crate::util::text(v)))
            .collect();
        let mut same = !shas.is_empty();
        for (repo, sha) in &shas {
            same = same && self.ctx.project.has(repo);
            if same {
                match saving::head(&env, repo) {
                    Ok(x) => same = x == *sha,
                    Err(e) => return Some(e.0),
                }
            }
        }
        if !same {
            return Some(
                "The commits changed since you opened this. Look again before you push.".into(),
            );
        }
        let g = &mut c.fm(fid).git;
        g.busy = true;
        g.error.clear();
        c.event(&format!(
            "{fid}: pushing {}, as you confirmed",
            shas.iter()
                .map(|x| x.0.as_str())
                .collect::<Vec<_>>()
                .join(" and ")
        ));
        let (me, fid) = (self.clone(), fid.to_string());
        std::thread::spawn(move || {
            let server = me.ctx.project.server_name();
            for (repo, sha) in shas {
                let pulled = me.pull(&fid, &mut env, &repo, &sha);
                if let Ok((_, merged)) = &pulled {
                    let mut c = me.lock();
                    c.fm(&fid).env = Some(env.clone());
                    if *merged {
                        c.event(&format!(
                            "{fid}: merged the latest {} into its branch in {repo}, before the push",
                            env.target(&repo)
                        ));
                    }
                    c.save(); // the branch has moved, whatever comes of the push
                }
                // stopped by the user just as it was settled
                let pulled = pulled.and_then(|x| me.lock().halted_now(Some(&fid)).map(|()| x));
                let done = pulled.and_then(|(sha, _)| {
                    saving::push(&env, &repo, &sha, server).map_err(Halt::from)
                });
                let mut c = me.lock();
                let g = &mut c.fm(&fid).git;
                match done {
                    Ok(Some(link)) => drop(g.links.insert(repo, link)),
                    Ok(None) => {}
                    Err(Halt::Failed(e)) => drop(g.error.insert(repo, head(&e, 2500).into())),
                    Err(Halt::Skipped) => drop(
                        g.error
                            .insert(repo, "You stopped the push, so nothing was sent.".into()),
                    ),
                    Err(_) => drop(g.error.insert(
                        repo,
                        "The push was stopped before it was done. Push again.".into(),
                    )),
                }
            }
            me.look(&fid);
            let mut c = me.lock();
            let stopped = c.f(&fid).skip.as_deref() == Some(PUSH);
            if stopped {
                c.fm(&fid).skip = None;
            }
            let g = &mut c.fm(&fid).git;
            (g.busy, g.at) = (false, Some(now()));
            let failed = g.error.keys().cloned().collect::<Vec<_>>().join(" and ");
            if failed.is_empty() {
                c.event(&format!(
                    "{fid}: pushed. Merge it on {server}, then mark it as merged"
                ));
            } else if stopped {
                c.event(&format!("{fid}: the push was stopped by you"));
            } else {
                c.event(&format!("{fid}: the push did not work for {failed}"));
                c.alert(&format!(
                    "{fid}: the push did not go through. Try again from the task."
                ));
            }
            c.land_after_push(&fid, stopped);
            c.save();
        });
        None
    }

    /// Bring in the latest of the target branch before a push. Conflicts are settled by an agent.
    /// Returns the commit to push, and whether git merged something in by itself.
    fn pull(&self, fid: &str, env: &mut Env, repo: &str, sha: &str) -> Go<(String, bool)> {
        Ok(match saving::pull(env, repo, sha)? {
            Pulled::Same => (sha.into(), false),
            Pulled::Merged(new) => (new, true),
            Pulled::Conflict(x) => (self.settle(fid, env, repo, sha, &x, For::Push)?, false),
        })
    }

    /// Have a small model write the messages. It gets the changes as text and has no tools.
    pub(super) fn draft(self: &Arc<Self>, c: &mut Held, fid: &str, repos: &Value) -> Refused {
        if let Some(why) = c.refuse_git(fid, false) {
            return Some(why);
        }
        let repos: Vec<(String, Vec<String>)> = self
            .ctx
            .project
            .keys()
            .into_iter()
            .map(|r| {
                let files = strings(repos, &r);
                (r, files)
            })
            .filter(|x| !x.1.is_empty())
            .collect();
        if repos.is_empty() {
            return Some("Tick at least one file.".into());
        }
        if c.f(fid)
            .git
            .draft
            .as_ref()
            .is_some_and(|d| d.state == "working")
        {
            return Some("A draft is already being written.".into());
        }
        if c.s.limit.until() > now() {
            return Some("Claude usage is used up for now. Write the message yourself, or try again after the reset.".into());
        }
        c.fm(fid).git.draft = Some(Draft {
            state: "working".into(),
            text: Texts::default(),
            error: String::new(),
            cost: 0.0,
        });
        let (me, fid) = (self.clone(), fid.to_string());
        std::thread::spawn(move || {
            let d = me.drafted(&fid, &repos);
            let mut c = me.lock();
            c.fm(&fid).git.draft = Some(d);
            c.save();
        });
        None
    }

    /// Have the messages written and tidy up afterwards. The cost counts for the task.
    pub(super) fn drafted(&self, fid: &str, repos: &[(String, Vec<String>)]) -> Draft {
        let mut d = Draft {
            state: "failed".into(),
            text: Texts::default(),
            error: String::new(),
            cost: 0.0,
        };
        if let Err(Halt::Failed(e)) = self.write_draft(fid, repos, &mut d) {
            d.error = head(&e, 300).into();
        }
        let mut c = self.lock();
        if let Some(Some(p)) = c.asking.remove(&format!("{fid}:draft")) {
            std::thread::spawn(move || p.kill()); // does nothing if it has ended
        }
        if !d.text.is_empty() {
            (d.state, d.error) = ("done".into(), String::new());
        } else if d.error.is_empty() {
            d.error = NO_ANSWER.into();
        }
        c.fm(fid).spent += d.cost;
        d
    }

    fn write_draft(&self, fid: &str, repos: &[(String, Vec<String>)], out: &mut Draft) -> Go<()> {
        let f = self.read(fid, Clone::clone);
        let env = f
            .env
            .as_ref()
            .ok_or_else(|| "the task has no workspace".to_string())?;
        let (mut recent, mut changes) = (vec![], vec![]);
        for (r, files) in repos {
            let log = saving::git(
                env,
                r,
                &["log", "-8", "--no-merges", "--format=%s", &env.start(r)],
            )?;
            recent.extend(log.lines().map(|s| format!("  {s}")));
            changes.push(format!("=== {r}\n{}", saving::digest(env, r, files)?));
        }
        let names = repos
            .iter()
            .map(|x| x.0.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let prompt = self.fill(
            "commit",
            fid,
            &[
                ("about", panel::about(&f)),
                ("recent", recent.join("\n")),
                ("repos", names),
                ("changes", changes.join("\n\n")),
            ],
        )?;
        let cfg = self.ctx.cfg().clone();
        let mut cmd = claude(&self.ctx.tools.claude, &cfg.draft_model);
        cmd.args([
            "--tools",
            "",
            "--max-budget-usd",
            &cfg.draft_budget_usd.to_string(),
            "--session-id",
            &uuid::Uuid::new_v4().to_string(),
        ])
        .current_dir(f.work());
        let mut raw = self.open_log(fid, "draft", json!({"step": "draft"}))?;
        let (p, pipe) = {
            let mut c = self.lock();
            if c.stopping {
                return Err(Halt::Stopped);
            }
            let (p, pipe) = Proc::piped(cmd)?;
            c.asking.insert(format!("{fid}:draft"), Some(p.clone()));
            (p, pipe)
        };
        let _timer = p.end_after(Duration::from_secs(120));
        begin(&p, &prompt);
        follow(pipe, &mut raw, |d| match d["type"].as_str().unwrap_or("") {
            "rate_limit_event" => drop(self.lock().note_limit(&d["rate_limit_info"])),
            "result" => {
                let (text, failed) = (field(d, "result"), truthy(d.get("is_error")));
                out.cost = number(d, "total_cost_usd");
                if failed {
                    out.error = head(&text, 200).into();
                } else if !text.trim().is_empty() {
                    out.text = saving::drafts(&text, &self.ctx.project.keys());
                    out.text.retain(|r, _| repos.iter().any(|x| x.0 == *r));
                    out.error = if out.text.is_empty() {
                        UNREADABLE.into()
                    } else {
                        String::new()
                    };
                }
                p.close();
            }
            _ => {}
        });
        p.wait();
        Ok(())
    }

    /// One of the task's commits, for the page.
    pub fn shown(&self, fid: &str, repo: &str, sha: &str) -> Value {
        let Some(env) = self.read(fid, |f| f.env.clone()) else {
            return json!({"error": "The task has no workspace."});
        };
        saving::shown(&env, repo, sha).unwrap_or_else(|e| json!({"error": tail(&e.0, 300)}))
    }
}
