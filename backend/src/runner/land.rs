//! *Review and merge for me*: a built task is reviewed, committed, merged into the branch it is meant for, and what runs
//! from that branch is started again. Every step looks at git first and does only what is missing, so this can start over
//! at any time.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::agents::Job;
use super::choose::Refused;
use super::saving::plain;
use super::settle::{For, few};
use super::{Core, Dev, Go, Halt, Runner};
use crate::envs;
use crate::os::slashes;
use crate::process::capture;
use crate::saving::{self, Landed, Pulled};
use crate::services;
use crate::state::{Env, Feature, Land, Point, Review, Stop, Texts};
use crate::util::{field, head, now, number, quoted, tail, truthy};

/// The reviewer's own fields.
const REVIEWED: &str = r#""must": [{"at": "repo/file:line", "text": "..."}], "remarks": [{"at": "repo/file:line", "text": "..."}]"#;
const CHANGED: &str = "Try again to have them reviewed as they are now.";
const BEGUN: &str = "The merge has begun, so this can no longer be turned off.";

/// The commands that show a repo's changed and its new files, from whatever folder they are run in.
fn to_see(repo: &Path, start: &str) -> [String; 2] {
    let at = quoted(&slashes(&repo.to_string_lossy()));
    [
        format!("git -C {at} diff {start}"),
        format!("git -C {at} status --short"),
    ]
}

/// Why a built task cannot be merged without the user looking at it, if it cannot.
fn blocked(f: &Feature) -> Option<String> {
    let result = f.result.as_ref()?;
    if result["checks"].as_object().is_some_and(|x| !x.is_empty()) {
        return Some("Its checks fail, so it cannot be merged by itself. Have them fixed first, for example with Request a change.".into());
    }
    let test = &result["test"];
    let failed = number(test, "failed");
    if failed > 0.0 {
        return Some(format!(
            "{failed} test case(s) failed, so it cannot be merged by itself. Have them fixed first, for example with Request a change."
        ));
    }
    let passed_over = f.skips.iter().any(|x| x == "test") || f.mark("test").is_some();
    (truthy(test.get("incomplete")) && !passed_over).then(|| {
        format!(
            "Testing was not finished, so it cannot be merged by itself: {}",
            field(test, "incomplete")
        )
    })
}

/// Whether it is too late to turn the choice off.
fn begun(land: &Land) -> bool {
    !land.merged.is_empty() || ["merge", "local", "after", "restart"].contains(&land.step.as_str())
}

/// The names of the branches the task is meant for: `dev` for `origin/dev`.
pub(super) fn devs(env: &Env) -> String {
    let mut all: Vec<&str> = Vec::new();
    for repo in env.bases.keys() {
        let name = env.target(repo).trim_start_matches("origin/");
        if !all.contains(&name) {
            all.push(name);
        }
    }
    all.join(" and ")
}

/// One thing the reviewer found. What is not understood still counts.
fn point(v: &Value) -> Point {
    let text = field(v, "text");
    if !text.is_empty() {
        return Point {
            at: field(v, "at"),
            text,
        };
    }
    Point {
        at: String::new(),
        text: v.as_str().map_or_else(|| v.to_string(), String::from),
    }
}

fn prints(env: &Env) -> Go<Texts> {
    let mut all = Texts::default();
    for repo in env.bases.keys() {
        all.insert(repo.clone(), saving::pending(env, repo, None)?.print);
    }
    Ok(all)
}

/// What was checked and tested before the review, in words.
fn results(f: &Feature) -> String {
    let skipped = |step: &str| f.skips.iter().any(|x| x == step);
    let none = json!({});
    let result = f.result.as_ref().unwrap_or(&none);
    let checks = if f.mark("checks").is_some() {
        "The user says they ran the checks themselves."
    } else if skipped("checks") || truthy(result.get("unchecked")) {
        "The user chose to skip the checks, so nothing was run."
    } else {
        "The project's checks (lint, tests, builds) showed no new failures."
    };
    let test = &result["test"];
    let tested = if f.mark("test").is_some() {
        "The user says they tested it themselves.".to_string()
    } else if skipped("test") {
        "The user chose to skip testing.".to_string()
    } else {
        format!(
            "Testing: {} cases passed, {} failed, {} are for the user to run.",
            number(test, "passed"),
            number(test, "failed"),
            number(test, "manual")
        )
    };
    let settled = f.land.as_ref().map(|x| &x.settled);
    let settled: Vec<String> = settled
        .into_iter()
        .flatten()
        .map(|(repo, files)| {
            format!(" After that, an agent settled a merge conflict in {repo}, in these files: {files}. Make sure that nothing of either side was lost there.")
        })
        .collect();
    format!("{checks} {tested}{}", settled.concat())
}

impl Core {
    /// Hand a task to the loop to be reviewed and merged: at the front of the queue.
    pub(super) fn begin_land(&mut self, fid: &str) {
        let f = self.fm(fid);
        let land = f.land.get_or_insert_with(Land::default);
        (land.on, land.going, land.stop) = (true, true, None);
        land.step.clear();
        if f.status != "merged" {
            f.status = "ready".into();
        }
        (f.queued, f.skip, f.gate) = (true, None, None);
        f.git.error.clear();
        self.place(fid, Some(""));
        self.event(&format!("{fid}: it will be reviewed and merged"));
    }

    /// The landing ends before the merge because the user wants it to.
    pub(super) fn end_land(&mut self, fid: &str) {
        let f = self.fm(fid);
        if let Some(land) = f.land.as_mut() {
            land.going = false;
            land.step.clear();
        }
        if f.status != "merged" {
            f.status = "built".into();
        }
        f.queued = false;
        f.stage.clear();
        f.git.busy = false;
        self.event(&format!("{fid}: it is not merged by itself now"));
    }

    /// Something is wrong: say what, and wait for the user.
    pub(super) fn stop_land(&mut self, fid: &str, text: &str) {
        let f = self.fm(fid);
        let Some(land) = f.land.as_mut() else { return };
        let late = ["push", "merge"].contains(&land.step.as_str()) || !land.merged.is_empty();
        land.going = false;
        land.stop = Some(Stop {
            step: land.step.clone(),
            text: text.into(),
            at: now(),
        });
        if f.status != "merged" {
            // from the push on, Push and Mark merged work as they do for any approved task
            if late {
                (f.status, f.before) = ("approved".into(), Some("built".into()));
            } else {
                f.status = "built".into();
            }
        }
        f.queued = false;
        f.stage.clear();
        f.git.busy = false;
        let title = f.title.clone();
        let line = text.lines().next().unwrap_or_default();
        self.event(&format!("{fid}: {}", head(line, 200)));
        self.alert(&format!(
            "{fid} {title}: it could not be merged by itself. Look at it."
        ));
    }

    /// The page's switch and buttons for *Review and merge for me*.
    pub(super) fn set_land(&mut self, fid: &str, d: &Value) -> Refused {
        let no = |x: &str| Some(x.to_string());
        let f = self.f(fid);
        let status = f.status.clone();
        let going = f.landing();
        if field(d, "do") == "fix" {
            let must = f
                .land
                .as_ref()
                .and_then(|x| x.review.as_ref())
                .map(|x| x.must.clone())
                .unwrap_or_default();
            if going || f.git.busy {
                return no("It is being worked on. Wait a moment.");
            }
            if must.is_empty() || !["built", "approved"].contains(&status.as_str()) {
                return no("There is nothing from a review to send back.");
            }
            if !f.steps.contains_key("spec") {
                return no(
                    "This task has no brainstorm to work from, so it cannot be sent back. Fix these by hand.",
                );
            }
            let lines: Vec<String> = must
                .iter()
                .map(|p| {
                    let at = if p.at.is_empty() {
                        String::new()
                    } else {
                        format!("{}: ", p.at)
                    };
                    format!("- {at}{}", p.text)
                })
                .collect();
            let text = format!(
                "The review found these things. Fix them:\n{}",
                lines.join("\n")
            );
            self.revise(fid, &text);
            return None;
        }
        if !truthy(d.get("on")) {
            let f = self.fm(fid);
            let land = f.land.as_mut()?;
            if going && begun(land) {
                return no(BEGUN);
            }
            (land.on, land.stop) = (false, None);
            // one that is running ends before its next step
            if going && self.current.as_deref() != Some(fid) {
                self.end_land(fid);
            }
            return None;
        }
        if ["deleted", "already_done", "in_progress"].contains(&status.as_str()) {
            return Some(format!(
                "{fid} is not built by Midas, so it cannot be merged from here."
            ));
        }
        if going {
            self.fm(fid).land.get_or_insert_with(Land::default).on = true;
            return None;
        }
        match status.as_str() {
            "built" | "approved" => {
                if !f.here() {
                    return no("This task's folder is not here, so it cannot be merged from here.");
                }
                if let Some(why) = blocked(f) {
                    return Some(why);
                }
                let (busy, advice) = (f.git.busy, field(d, "text").trim().to_string());
                if !advice.is_empty() {
                    self.fm(fid).git.advice = advice;
                }
                if busy {
                    // it begins when the push is done
                    let land = self.fm(fid).land.get_or_insert_with(Land::default);
                    (land.on, land.stop) = (true, None);
                    self.event(&format!(
                        "{fid}: it will be reviewed and merged when the push is done"
                    ));
                    return None;
                }
                self.begin_land(fid);
            }
            "merged" => {
                let Some(stop) = f.land.as_ref().and_then(|x| x.stop.as_ref()) else {
                    return Some(format!("{fid} is already merged."));
                };
                let again = stop.step == "after";
                if let Some(land) = self.fm(fid).land.as_mut().filter(|_| again) {
                    land.ran = 0;
                }
                self.begin_land(fid);
            }
            _ => {
                let land = self.fm(fid).land.get_or_insert_with(Land::default);
                (land.on, land.stop) = (true, None);
            }
        }
        None
    }
}

impl Runner {
    pub(super) fn land(self: &Arc<Self>, fid: &str) -> Go<()> {
        if self.read(fid, |f| f.status != "merged") && !self.merge(fid)? {
            return Ok(());
        }
        self.after_the_merge(fid)
    }

    /// Change what is remembered about the landing, and save it.
    fn note_land(&self, fid: &str, change: impl FnOnce(&mut Land)) {
        let mut c = self.lock();
        change(c.fm(fid).land.get_or_insert_with(Land::default));
        c.save();
    }

    fn landing_of(&self, fid: &str) -> Land {
        self.read(fid, |f| f.land.clone().unwrap_or_default())
    }

    fn busy(&self, fid: &str, busy: bool) {
        let mut c = self.lock();
        c.fm(fid).git.busy = busy;
        c.save();
    }

    /// The user turned it off or asked for a change while this was not yet merging. True: it has ended.
    fn called_off(c: &mut Core, fid: &str) -> bool {
        let f = c.f(fid);
        let off = f.land.as_ref().is_none_or(|x| {
            x.merged.is_empty()
                && !["local", "after", "restart"].contains(&x.step.as_str())
                && (!x.on || f.next_round)
        }) && f.status != "merged";
        if off {
            c.end_land(fid);
        }
        off
    }

    /// Between steps: wait if building is held up, and end here if the user wants that. False: it has ended.
    fn go_on(&self, fid: &str, step: &str) -> Go<bool> {
        self.busy(fid, false); // nothing is busy while this waits
        self.gate(Some(fid))?;
        let mut c = self.lock();
        if Self::called_off(&mut c, fid) {
            return Ok(false);
        }
        let dev = c.f(fid).env.as_ref().map(devs).unwrap_or_default();
        let f = c.fm(fid);
        let text = match step {
            "start" => "getting ready to review and merge".to_string(),
            "review" => "reviewing the changes (Opus)".into(),
            "commit" => "committing the changes".into(),
            "update" => format!("bringing in the latest {dev}"),
            "checks" => {
                format!("running lint, tests and builds again, with the latest {dev} (no AI)")
            }
            "push" => "pushing its branch".into(),
            "merge" => format!("merging into {dev}"),
            "local" => format!("updating your own {dev}"),
            "after" => "running the project's commands after the merge".into(),
            _ => "restarting your services".into(),
        };
        f.land.get_or_insert_with(Land::default).step = step.into();
        if f.status != "merged" {
            f.status = "building".into();
        }
        f.git.busy = ["update", "push", "merge"].contains(&step);
        c.stage(fid, &text);
        Ok(true)
    }

    /// Everything up to and including the merge. False: the user ended it.
    fn merge(self: &Arc<Self>, fid: &str) -> Go<bool> {
        if !self.go_on(fid, "start")? {
            return Ok(false);
        }
        self.may_land(fid)?;
        if !self.review(fid)? || !self.commit_reviewed(fid)? {
            return Ok(false);
        }
        let mut moved = false;
        loop {
            let Some(settled) = self.bring_in(fid)? else {
                return Ok(false);
            };
            // the commands after the merge run in its folder, and may follow no checks
            if !self.ctx.project.after_merge.is_empty() {
                self.restore_for(fid, &self.env(fid)?, For::Landing)?;
            }
            // nobody has read what an agent made of a conflict
            if settled && (!self.review(fid)? || !self.commit_reviewed(fid)?)
                || !self.go_on(fid, "push")?
            {
                return Ok(false);
            }
            self.push_branch(fid)?;
            if !self.go_on(fid, "merge")? {
                return Ok(false);
            }
            let Some(repo) = self.merge_in(fid)? else {
                break;
            };
            if std::mem::replace(&mut moved, true) {
                let env = self.env(fid)?;
                let dev = env.target(&repo).trim_start_matches("origin/");
                return Err(self.stuck(
                    fid,
                    format!("{dev} in {repo} moved again while this was being merged. Try again."),
                ));
            }
        }
        let mut c = self.lock();
        let dev = c.f(fid).env.as_ref().map(devs).unwrap_or_default();
        let f = c.fm(fid);
        (f.status, f.queued, f.git.busy, f.git.at) = ("merged".into(), false, false, Some(now()));
        f.git.error.clear();
        c.event(&format!("{fid}: reviewed and merged into {dev}"));
        Ok(true)
    }

    /// Take over what is committed, and see whether anything speaks against merging.
    fn may_land(&self, fid: &str) -> Go<()> {
        let (env, why) = {
            let mut c = self.lock();
            c.adopt(fid);
            c.save();
            (c.f(fid).env.clone(), blocked(c.f(fid)))
        };
        if let Some(why) = why {
            return Err(Halt::Failed(why));
        }
        let env = env.ok_or_else(|| "The task has no workspace.".to_string())?;
        for repo in env.bases.keys() {
            if env.target(repo) == "origin/HEAD" {
                return Err(Halt::Failed("The project does not say which branch this work is meant for. Set \"base\" in its midas.json.".into()));
            }
            let n = saving::ahead(&env, repo)?;
            if n > 0 {
                let dev = env.target(repo).trim_start_matches("origin/");
                return Err(Halt::Failed(format!(
                    "Your own {dev} in {repo} has {n} commit(s) that the server does not have. Push or remove them first, then try again."
                )));
            }
        }
        Ok(())
    }

    /// Have a new agent read all changes, unless one passed exactly these already.
    fn review(self: &Arc<Self>, fid: &str) -> Go<bool> {
        let env = self.env(fid)?;
        let now_ = prints(&env)?;
        let land = self.landing_of(fid);
        let same = land.print == now_;
        if same && land.review.as_ref().is_some_and(|x| x.must.is_empty()) {
            return Ok(true);
        }
        if !self.go_on(fid, "review")? {
            return Ok(false);
        }
        let n = {
            let mut c = self.lock();
            let f = c.fm(fid);
            let n = f.land.as_ref().map_or(0, |x| x.n);
            let key = format!("review-{n}");
            // one that was interrupted, or has answered but was not read, goes on
            let carry_on = same
                && land.review.is_none()
                && (f.pending.contains_key(&key)
                    || f.steps.get(&key).is_some_and(|x| x["must"].is_array()));
            let n = if carry_on { n } else { n + 1 };
            if !carry_on {
                f.pending.retain(|k, _| !k.starts_with("review-"));
                let land = f.land.get_or_insert_with(Land::default);
                (land.n, land.print, land.review) = (n, now_.clone(), None);
            }
            c.save();
            n
        };
        let (key, agent) = (format!("review-{n}"), format!("reviewer-{n}"));
        let about = [
            ("results", self.read(fid, results)),
            ("changes", self.changes_to_review(&env)?),
        ];
        let budget = self.ctx.cfg().review_budget_usd;
        let out = self.step(
            fid,
            Job {
                key: key.clone(),
                agent: agent.clone(),
                opus: true,
                prompt: self.fill("review", fid, &about)?,
                fields: REVIEWED,
                budget: Some(budget),
                decided: false,
            },
        );
        let out = match out {
            Ok(x) => x,
            Err(e) => {
                let mut c = self.lock();
                // a new reviewer next time, unless this one was only stopped or held
                if matches!(e, Halt::Budget | Halt::Failed(_)) && c.halted_now(Some(fid)).is_ok() {
                    c.fm(fid).pending.shift_remove(&key);
                    c.save();
                }
                return Err(e);
            }
        };
        self.untouched(fid)?;
        if prints(&env)? != now_ {
            return Err(Halt::Failed(format!(
                "The files changed while they were being reviewed, so nothing was committed. {CHANGED}"
            )));
        }
        let Some(must) = out["must"].as_array() else {
            return Err(Halt::Failed(
                "The reviewer's answer could not be read, so the changes did not pass. Try again."
                    .into(),
            ));
        };
        let review = Review {
            summary: field(&out, "summary"),
            must: must.iter().map(point).collect(),
            remarks: crate::util::list(&out, "remarks")
                .iter()
                .map(point)
                .collect(),
            cost: self.read(fid, |f| f.agents.get(&agent).map_or(0.0, |a| a.cost)),
            at: now(),
        };
        let found = review.must.len();
        self.note_land(fid, |x| x.review = Some(review));
        if found > 0 {
            return Err(Halt::Failed(format!(
                "The review found {found} thing(s) that must be fixed."
            )));
        }
        Ok(true)
    }

    /// Where the reviewer finds the changes.
    fn changes_to_review(&self, env: &Env) -> Go<String> {
        let changed = self.ws.changed(env, true)?;
        let mut out = Vec::new();
        for repo in env.bases.keys() {
            let (_, never) = saving::left(env, repo)?;
            let names = changed
                .get(repo)
                .filter(|x| !x.is_empty())
                .map_or_else(|| "none".into(), |x| x.join(", "));
            let [diff, status] = to_see(&env.repo(repo), &env.start(repo));
            let mut text = format!(
                "- In `{repo}`: `{diff}` shows the changed files and `{status}` the new ones. Files: {names}."
            );
            if !never.is_empty() {
                let _ = write!(
                    text,
                    " Never committed, so they will not be merged: {}.",
                    never.join(", ")
                );
            }
            out.push(text);
        }
        Ok(out.join("\n"))
    }

    /// Commit exactly what was reviewed.
    fn commit_reviewed(&self, fid: &str) -> Go<bool> {
        let mut env = self.env(fid)?;
        let reviewed = self.landing_of(fid).print;
        let changed = || {
            Halt::Failed(format!(
                "The files changed after they were reviewed, so they were not committed. {CHANGED}"
            ))
        };
        if prints(&env)? != reviewed {
            return Err(changed());
        }
        let mut left = Vec::new();
        for repo in env.bases.keys() {
            let files: Vec<String> = saving::left(&env, repo)?.0.into_keys().collect();
            if !files.is_empty() {
                left.push((repo.clone(), files));
            }
        }
        if left.is_empty() {
            return Ok(true);
        }
        if !self.go_on(fid, "commit")? {
            return Ok(false);
        }
        let draft = self.drafted(fid, &left);
        self.gate(Some(fid))?;
        {
            let mut c = self.lock();
            if Self::called_off(&mut c, fid) {
                return Ok(false);
            }
            c.fm(fid).git.busy = true;
            c.save();
        }
        let f = self.read(fid, Clone::clone);
        let status = saving::status(&f)?;
        for (repo, files) in &left {
            let text = draft
                .text
                .get(repo)
                .cloned()
                .unwrap_or_else(|| plain(&f, repo, &status));
            let seen = reviewed.get(repo).map_or("", String::as_str);
            let sha = saving::commit(&mut env, repo, files, &text, seen)?;
            let mut c = self.lock();
            let f = c.fm(fid);
            f.git.mine.push(sha);
            f.git.msg.shift_remove(repo);
            f.env = Some(env.clone());
            c.save();
        }
        self.busy(fid, false);
        if prints(&env)? != reviewed {
            return Err(changed()); // a commit hook changed files
        }
        Ok(true)
    }

    /// Merge the latest target branch into the task's branch, and check again if that brought something in.
    /// Returns whether a conflict was settled, which has to be reviewed; None if the user ended it.
    fn bring_in(&self, fid: &str) -> Go<Option<bool>> {
        let remembered = self.landing_of(fid).check;
        // saved first: if the program ends in the middle, the checks run anyway
        self.note_land(fid, |x| x.check = true);
        if !self.go_on(fid, "update")? {
            return Ok(None);
        }
        let mut env = self.env(fid)?;
        let repos: Vec<String> = env.bases.keys().cloned().collect();
        let (mut came, mut settled) = (false, false);
        for repo in &repos {
            if self.landing_of(fid).merged.contains_key(repo) {
                continue;
            }
            let sha = saving::head(&env, repo)?;
            if let Pulled::Conflict(x) = saving::pull(&mut env, repo, &sha)? {
                self.settle(fid, &mut env, repo, &sha, &x, For::Landing)?;
                // its checks have passed, and `print` stays, so that the review sees something new
                self.note_land(fid, |l| {
                    l.settled.insert(repo.clone(), x.files.join(", "));
                });
                settled = true;
                continue;
            }
            let tree = saving::tree(&env, repo, &saving::head(&env, repo)?)?;
            let mut c = self.lock();
            let f = c.fm(fid);
            f.env = Some(env.clone());
            let land = f.land.get_or_insert_with(Land::default);
            if land.print.get(repo) != Some(&tree) {
                land.print.insert(repo.clone(), tree);
                came = true;
            }
            c.save();
        }
        self.busy(fid, false);
        self.note_land(fid, |x| x.check = remembered || came);
        if !(remembered || came) {
            return Ok(Some(settled));
        }
        if !self.go_on(fid, "checks")? {
            return Ok(None);
        }
        let bad = self.checked(fid, &env, For::Landing)?;
        if !bad.is_empty() {
            let names = bad.keys().cloned().collect::<Vec<_>>().join(", ");
            return Err(Halt::Failed(format!(
                "With the latest {} these checks fail: {names}.\n{}",
                devs(&env),
                few(&bad, 5)
            )));
        }
        self.note_land(fid, |x| x.check = false);
        Ok(Some(settled))
    }

    /// The task's head in a repo, which has to hold exactly what was reviewed.
    fn reviewed_head(&self, fid: &str, env: &Env, repo: &str) -> Go<String> {
        let sha = saving::head(env, repo)?;
        if self.landing_of(fid).print.get(repo) == Some(&saving::tree(env, repo, &sha)?) {
            return Ok(sha);
        }
        Err(Halt::Failed(format!(
            "{repo} no longer holds what was reviewed, so it was not sent. {CHANGED}"
        )))
    }

    /// A stop at or after the push: the card gets its links first.
    fn stuck(&self, fid: &str, why: String) -> Halt {
        self.busy(fid, false);
        self.look(fid);
        Halt::Failed(why)
    }

    /// Send the task's branch to the server, in every repo that has something new for the target.
    fn push_branch(&self, fid: &str) -> Go<()> {
        let env = self.env(fid)?;
        let merged = self.landing_of(fid).merged;
        let server = self.ctx.project.server_name();
        for repo in env.bases.keys() {
            if merged.contains_key(repo) || !saving::remote(&env, repo) {
                continue;
            }
            let sha = self.reviewed_head(fid, &env, repo)?;
            if saving::landed(&env, repo, &sha)?.is_some() {
                continue;
            }
            match saving::push(&env, repo, &sha, server) {
                Ok(Some(link)) => {
                    let mut c = self.lock();
                    c.fm(fid).git.links.insert(repo.clone(), link);
                    c.save();
                }
                Ok(None) => {}
                Err(e) => return Err(self.stuck(fid, format!("{repo}: {e}"))),
            }
        }
        Ok(())
    }

    /// Merge into the target branch, repo by repo. Returns the repo whose target moved, so that it is brought in again.
    fn merge_in(&self, fid: &str) -> Go<Option<String>> {
        let env = self.env(fid)?;
        for repo in env.bases.keys() {
            let merged = self.landing_of(fid).merged;
            if merged.contains_key(repo) {
                continue;
            }
            let sha = self.reviewed_head(fid, &env, repo)?;
            match saving::land(&env, repo, &sha)? {
                Landed::In(commit) => self.note_land(fid, |x| {
                    x.merged.insert(repo.clone(), commit);
                }),
                Landed::Moved => return Ok(Some(repo.clone())),
                Landed::Refused(why) => {
                    let dev = env.target(repo).trim_start_matches("origin/");
                    let mut text = if saving::remote(&env, repo) {
                        format!(
                            "The server did not accept the merge into {dev} in {repo}: {why}\nThe task's branch is pushed, so you can merge it there and then press Mark merged."
                        )
                    } else {
                        format!("The merge into {dev} in {repo} did not work: {why}")
                    };
                    if !merged.is_empty() {
                        let done = merged.keys().cloned().collect::<Vec<_>>().join(" and ");
                        let _ = write!(
                            text,
                            "\n{done} is in {dev} already; trying again does only the rest."
                        );
                    }
                    return Err(self.stuck(fid, text));
                }
            }
        }
        Ok(None)
    }

    /// Update the user's own copy, run the project's commands and restart what runs from it.
    fn after_the_merge(&self, fid: &str) -> Go<()> {
        if !self.go_on(fid, "local")? {
            return Ok(());
        }
        let env = self.env(fid)?;
        let merged = self.landing_of(fid).merged;
        let (mut notes, mut updated) = (Vec::new(), Vec::new());
        for (repo, commit) in &merged {
            let Some(own) = self.ctx.project.repo(repo).map(|r| self.ctx.repo(r)) else {
                continue;
            };
            match saving::forward(&env, repo, &own, commit) {
                Ok(local) => {
                    notes.extend(local.note);
                    if local.files {
                        updated.push(repo.clone());
                    }
                }
                Err(e) => notes.push(format!("Your copy of {repo} could not be updated. {e}")),
            }
        }
        self.note_land(fid, |x| x.notes = notes);
        self.remember_services(fid, &updated);
        if !self.run_after_merge(fid, &env)? {
            return Ok(());
        }
        let running = self.landing_of(fid).services;
        if self.lock().active().is_none() && !running.is_empty() {
            if !self.go_on(fid, "restart")? {
                return Ok(());
            }
            let names = self.restart_services(&running)?;
            self.note_land(fid, |x| x.notes.push(format!("Restarted {names}.")));
        } else if self.ctx.project.after_merge.is_empty() {
            self.note_land(fid, |x| {
                x.notes.push("There was nothing to restart.".into());
            });
        }
        self.landed_for_good(fid, &env)
    }

    /// Note which of the user's services have to be started again, before a command can end them. What was noted
    /// on an earlier try stays: a restart that failed leaves its service stopped.
    fn remember_services(&self, fid: &str, updated: &[String]) {
        let mut ids = self.landing_of(fid).services;
        for s in &self.ctx.project.services {
            let concerned = if s.repo.is_empty() {
                !updated.is_empty()
            } else {
                updated.contains(&s.repo)
            };
            if concerned && !ids.contains(&s.id) && services::alive(&self.ctx, None, s) {
                ids.push(s.id.clone());
            }
        }
        self.note_land(fid, |x| x.services = ids);
    }

    fn run_after_merge(&self, fid: &str, env: &Env) -> Go<bool> {
        let lines = &self.ctx.project.after_merge;
        let ran = self.landing_of(fid).ran;
        if ran >= lines.len() {
            return Ok(true);
        }
        if !self.go_on(fid, "after")? {
            return Ok(false);
        }
        // kept over a second try, so that a program replaced by the first one still counts
        if self.landing_of(fid).program.is_empty() {
            let program = envs::stamp(&self.ctx.program);
            self.note_land(fid, |x| x.program = program);
        }
        for line in &lines[ran..] {
            self.gate(Some(fid))?;
            let out = envs::after_merge(&self.ctx, env, line)?;
            self.lock().halted_now(Some(fid))?;
            if !out.ok {
                return Err(Halt::Failed(format!(
                    "{line} did not work after the merge.\n{}",
                    tail(out.out.trim(), 1500)
                )));
            }
            self.note_land(fid, |x| x.ran += 1);
        }
        Ok(true)
    }

    /// Restart these of the user's services, as the Services tab does. Returns their names.
    fn restart_services(&self, ids: &[String]) -> Go<String> {
        let names = ids
            .iter()
            .filter_map(|x| self.ctx.project.service(x))
            .map(|s| s.name.clone())
            .collect::<Vec<_>>()
            .join(" and ");
        {
            let mut c = self.lock();
            while c.dev.busy.is_some() {
                c.halted_now(None)?;
                c = self.nap(c, Duration::from_secs(1));
            }
            c.dev.busy = Some(format!("Restarting {names}"));
        }
        let done = services::control(&self.ctx, None, "restart", ids);
        let (good, text) = done.unwrap_or_else(|e| (false, e.0));
        let what = if good {
            format!("{names} restarted")
        } else {
            format!("Restarting {names} did not work")
        };
        self.lock().dev = Dev {
            busy: None,
            last: Some(json!({"ok": good, "what": what, "text": tail(&text, 6000), "at": now()})),
        };
        if good {
            Ok(names)
        } else {
            Err(Halt::Failed(format!(
                "{names} did not restart. See Services."
            )))
        }
    }

    /// All done. If the commands replaced the Midas program, it starts again.
    fn landed_for_good(&self, fid: &str, env: &Env) -> Go<()> {
        self.slim(fid, env);
        let replaced = {
            let mut c = self.lock();
            let f = c.fm(fid);
            f.stage.clear();
            let land = f.land.get_or_insert_with(Land::default);
            (land.on, land.going, land.stop) = (false, false, None);
            land.step.clear();
            land.services.clear();
            let notes = land.notes.join(" ");
            let program = std::mem::take(&mut land.program);
            c.event(format!("{fid}: done. {notes}").trim_end());
            !program.is_empty() && program != envs::stamp(&self.ctx.program)
        };
        if replaced {
            self.start_again(fid)?;
        }
        Ok(())
    }

    fn start_again(&self, fid: &str) -> Go<()> {
        self.gate(None)?;
        {
            let mut c = self.lock();
            while !c.procs.is_empty() || !c.asking.is_empty() || c.dev.busy.is_some() {
                c.halted_now(None)?;
                c = self.nap(c, Duration::from_secs(1));
            }
        }
        // a program that cannot run would leave nothing behind
        let mut help = std::process::Command::new(PathBuf::from(&self.ctx.program));
        help.arg("--help");
        let why = match capture(help, None, true, Duration::from_secs(20)) {
            Ok(x) if x.ok && x.out.contains("Midas") => None,
            Ok(x) => Some(tail(x.out.trim(), 300).to_string()),
            Err(e) => Some(e.0),
        };
        if let Some(why) = why {
            let text = format!("The new Midas could not be started, so this one goes on: {why}");
            let mut c = self.lock();
            if let Some(land) = c.fm(fid).land.as_mut() {
                land.notes.push(text.clone());
            }
            c.event(&format!("{fid}: {text}"));
            c.alert(&text);
            return Ok(());
        }
        {
            let mut c = self.lock();
            c.relaunch = true;
            c.resume = c.s.paused.is_none();
            c.event("Midas was replaced by the new version and starts again");
        }
        self.shutdown();
        Err(Halt::Stopped)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_reviewers_commands_work_from_any_folder_and_the_guard_lets_them() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("a b/repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        git(&["init", "-q"]);
        fs::write(repo.join("changed.txt"), "1\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        fs::write(repo.join("changed.txt"), "2\n").unwrap();
        fs::write(repo.join("new.txt"), "n\n").unwrap();

        for (command, file) in to_see(&repo, "HEAD").iter().zip(["changed.txt", "new.txt"]) {
            let out = crate::os::shell(command).current_dir("/").output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && said.contains(file),
                "{command}: {out:?}"
            );
            let call = json!({"tool_name": "Bash", "tool_input": {"command": command}});
            assert_eq!(
                crate::guard::check(&call, OsStr::new("/w"), ""),
                None,
                "{command}"
            );
        }
    }
}
