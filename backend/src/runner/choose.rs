//! Choosing what is built next, and the board's moves on a task. A move returns the reason if it is not possible.
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::{Core, MARKS, STOPS, belongs, end_all, records};
use crate::panel;
use crate::state::{Feature, From, slugify};
use crate::util::{field, now, strings, truthy};

/// The user takes over: the task is no longer merged by itself.
fn by_hand_now(f: &mut Feature) {
    if let Some(land) = f.land.as_mut() {
        (land.on, land.going, land.stop) = (false, false, None);
    }
}

/// None: done. Otherwise why it cannot be done, for the user.
pub type Refused = Option<String>;

#[expect(
    clippy::unnecessary_wraps,
    reason = "it stands for a refusal wherever a move returns"
)]
fn no(why: impl Into<String>) -> Refused {
    Some(why.into())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A description as it is kept: its lines, blank lines and indentation stay, other extra spaces go.
fn clean_lines(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let words = one_line(line);
            if words.is_empty() {
                return words;
            }
            let indent = line.strip_suffix(line.trim_start()).unwrap_or_default();
            format!("{indent}{words}")
        })
        .collect();
    lines.join("\n").trim().to_string()
}

/// The whole requirement. Several lines start below the title, so that agents see the first point as a point.
fn line_of(fid: &str, title: &str, text: &str) -> String {
    let gap = if text.contains('\n') { '\n' } else { ' ' };
    format!("**{fid} {title}**{gap}{text}")
}

/// A title as it is kept: one line, without the stars that mark it in the list of requirements.
pub(super) fn title_of(text: &str) -> String {
    crate::util::head(&one_line(&text.replace('*', "")), 140).to_string()
}

impl Core {
    /// Nothing has to wait for this task (any more).
    pub(super) fn landed(&self, fid: &str) -> bool {
        self.s
            .features
            .get(fid)
            .is_none_or(|f| f.is(&["merged", "already_done", "deleted"]))
    }

    /// Features that must land before this one, and are not usable yet.
    pub fn unmet(&self, f: &Feature) -> Vec<String> {
        self.open_waits(&f.depends_on, f.landing())
    }

    /// Which of these waits still hold a task up. `landing`: it is to be merged by itself.
    fn open_waits(&self, waits: &[String], landing: bool) -> Vec<String> {
        let open: Vec<String> = waits.iter().filter(|d| !self.landed(d)).cloned().collect();
        // a task to be merged by itself must not take another's unmerged work along
        if !landing
            && self.ctx.cfg().local_commits
            && open.len() == 1
            && self.s.features[&open[0]].is(&["built", "approved"])
        {
            return vec![]; // build on top of that branch
        }
        open
    }

    /// Whether following the waits from these tasks arrives at `fid`.
    fn leads_to(&self, from: &[&String], fid: &str) -> bool {
        let mut next = from.to_vec();
        let mut seen = HashSet::new();
        while let Some(id) = next.pop() {
            if id == fid {
                return true;
            }
            // circles that are there already must not go round for ever
            if seen.insert(id)
                && let Some(f) = self.s.features.get(id)
            {
                next.extend(&f.depends_on);
            }
        }
        false
    }

    /// What was started comes first, then the user's queue, then (if allowed) the backlog in its own order.
    pub(super) fn next_feature(&self, backlog: bool) -> Option<String> {
        if let Some(f) = self.ordered().find(|f| f.status == "building") {
            return Some(f.id.clone());
        }
        if let Some(f) = self.ordered().find(|f| f.status == "merged" && f.landing()) {
            return Some(f.id.clone());
        }
        let full = self.full(); // don't pile up summaries nobody has read
        let read = |f: &&Feature| {
            !full
                || f.now
                || self.s.auto_mode.decides()
                || f.landing()
                || !f.stops.iter().any(|x| x == "brainstorm")
                || f.passed.iter().any(|x| x == "0-brainstorm")
                || f.gate.is_some()
        };
        let can: Vec<&Feature> = self
            .ordered()
            .filter(|f| f.status == "ready" && self.unmet(f).is_empty())
            .filter(read)
            .collect();
        can.iter()
            .find(|f| f.queued)
            .or_else(|| can.first().filter(|_| backlog))
            .map(|f| f.id.clone())
    }

    /// Tell the user once when nothing can be built until they review or merge a task.
    /// `backlog`: the loop may take tasks from it now.
    pub(super) fn stand_still(&mut self, backlog: bool) {
        // auto mode may have looked for work for minutes, so the pause and the next task are checked again
        if self.s.stood_still || self.s.paused.is_some() || self.next_feature(backlog).is_some() {
            return;
        }
        let cards = panel::needs(&self.s);
        if cards
            .iter()
            .any(|x| x["kind"] == "question" || x["kind"] == "approve")
        {
            return; // the user was told of that already
        }
        let Some((f, n)) = self.holds_most(backlog) else {
            return;
        };
        // this alert may replace the ones of these cards
        let others = cards
            .iter()
            .filter(|x| x["now"] == true && x["feature"] != f.id)
            .count();
        let more = match others {
            0 => String::new(),
            1 => "\n1 other thing needs you.".into(),
            _ => format!("\n{others} other things need you."),
        };
        let text = format!(
            "Building stands still: all remaining tasks wait for others. {} {} {} first, {n} {} for it.{more}",
            if f.status == "approved" {
                "Merge"
            } else {
                "Review or merge"
            },
            f.id,
            f.title,
            if n == 1 { "task waits" } else { "tasks wait" },
        );
        self.s.stood_still = true; // also with alerts off: switching them on must not set off an old one
        self.save();
        self.notify(text);
    }

    /// The finished task that most of the remaining ones wait for, directly or through others, and how many do.
    /// None if there is none, or while one of these is being pushed or merged.
    fn holds_most(&self, backlog: bool) -> Option<(&Feature, usize)> {
        let left = |f: &Feature| f.status == "ready" && (f.queued || backlog);
        let finished = |f: &Feature| f.is(&["built", "approved", "in_progress"]);
        let mut held: HashMap<&str, usize> = HashMap::new();
        for f in self.ordered().filter(|f| left(f)) {
            let (mut next, mut seen) = (vec![f], HashSet::new());
            while let Some(x) = next.pop() {
                let waits = x.depends_on.iter().filter_map(|d| self.s.features.get(d));
                // not through failed or paused ones: merging what they wait for would start nothing
                for d in waits.filter(|d| left(d) || finished(d)) {
                    // circles must not go round for ever
                    if seen.insert(d.id.as_str()) {
                        next.push(d);
                        if finished(d) {
                            *held.entry(&d.id).or_default() += 1;
                        }
                    }
                }
            }
        }
        let holding: Vec<(&Feature, usize)> = self
            .ordered()
            .filter_map(|f| Some((f, *held.get(f.id.as_str())?)))
            .collect();
        if holding.iter().any(|(f, _)| f.git.busy) {
            return None;
        }
        // on a tie the first in the order of the board
        holding.into_iter().min_by_key(|(_, n)| Reverse(*n))
    }

    /// How many tasks are set aside until the user approves their summary.
    pub(super) fn undecided(&self) -> usize {
        self.s
            .features
            .values()
            .filter(|f| f.status == "waiting" && f.waiting().is_some())
            .count()
    }
    pub(super) fn full(&self) -> bool {
        self.ctx
            .cfg()
            .max_waiting_approvals
            .is_some_and(|n| n > 0 && self.undecided() >= n)
    }

    /// Stop the feature being built. `how` says what becomes of it: hold, delete or skip.
    pub(super) fn halt(&mut self, fid: &str, how: &str) {
        self.fm(fid).skip = Some(how.into());
        if self.current.as_deref() != Some(fid) {
            return self.halted(fid); // nothing is running yet: building is stopped, or has not got to it
        }
        let procs = self
            .procs
            .iter()
            .filter(|(k, _)| k.0 == fid)
            .map(|x| x.1.clone())
            .chain(self.ctx.checks_running())
            .collect();
        self.wake.notify_all();
        std::thread::spawn(move || end_all(procs));
    }

    pub(super) fn halted(&mut self, fid: &str) {
        // skipping a landing turns it off
        if self.f(fid).landing() && !matches!(self.f(fid).skip.as_deref(), Some("hold" | "delete"))
        {
            let f = self.fm(fid);
            f.skip = None;
            if let Some(land) = f.land.as_mut() {
                land.on = false;
            }
            return self.end_land(fid);
        }
        let f = self.fm(fid);
        let merged = f.status == "merged";
        let (status, text) = match f.skip.take().as_deref() {
            // its delete was undone while the work after the merge was stopping
            Some("hold") if merged => ("merged", "restored by you. It goes on after its merge"),
            Some("hold") => ("paused", "paused by you. It continues from the same point"),
            Some("delete") => ("deleted", "deleted by you"),
            _ => ("skipped", "skipped"),
        };
        let was = if merged { "merged" } else { "paused" };
        (f.queued, f.status, f.was) = (false, status.into(), Some(was.into()));
        f.was_queued = false; // a stopped task comes back on hold, or merged
        self.event(&format!("{fid}: {text}"));
    }

    /// Move within the order: behind the task `after`, to the very front (""), or to the end (None).
    pub(super) fn place(&mut self, fid: &str, after: Option<&str>) {
        if after == Some(fid) {
            return;
        }
        let o = &mut self.s.order;
        o.retain(|x| x != fid);
        let at = match after {
            Some("") => 0,
            Some(x) => o.iter().position(|y| y == x).map_or(o.len(), |i| i + 1),
            None => o.len(),
        };
        o.insert(at, fid.into());
    }

    /// Put a task in the queue or the backlog.
    fn put(&mut self, fid: &str, queue: bool, after: Option<&str>) -> Refused {
        let f = self.f(fid);
        let st = f.status.clone();
        match st.as_str() {
            "building" => return no(format!("{fid} is being built. Pause it first.")),
            "built" | "merged" | "approved" => {
                return no(format!(
                    "{fid} is already built. Use 'Request a change' on its page to have it worked on again."
                ));
            }
            "waiting" => {
                return no(format!(
                    "{fid} is waiting for your {}.",
                    if f.gate.is_some() {
                        "OK on its summary"
                    } else {
                        "answer to its question"
                    }
                ));
            }
            "skipped" | "failed" => self.fresh_agents(fid), // retry with new agents; finished steps are kept
            _ => {}
        }
        let f = self.fm(fid);
        // it said "already done" or "blocked": ask afresh
        if f.steps
            .get("spec")
            .map(|s| field(s, "verdict"))
            .is_some_and(|v| !v.is_empty() && v != "build")
        {
            f.steps.retain(|k, _| k.split('-').next() != Some("spec"));
            f.passed.clear();
            f.gate = None;
        }
        if st == "already_done" {
            f.note = format!(
                "{}\nUser: build this anyway; work out what is still missing.",
                f.note
            )
            .trim()
            .into();
        }
        let end = self.reply_by(); // its clock did not count while the task was on hold
        self.open_questions(fid)
            .for_each(|q| q.deadline = q.deadline.max(end));
        if st != "ready" {
            self.adopt(fid);
        }
        let f = self.fm(fid);
        (f.status, f.skip, f.queued) = ("ready".into(), None, queue);
        self.place(fid, if queue { after } else { after.or(Some("")) });
        None
    }

    /// Build this one now. Whatever is being built is put on hold.
    fn start(&mut self, fid: &str, force: bool) -> Refused {
        let waits = self.unmet(self.f(fid));
        if !waits.is_empty() && !force {
            return no(format!("{fid} waits for {}.", waits.join(", ")));
        }
        if let Some(why) = self.put(fid, true, Some("")) {
            return Some(why);
        }
        let f = self.fm(fid);
        f.depends_on.retain(|d| !waits.contains(d));
        f.now = true;
        let others: Vec<String> = self
            .s
            .features
            .values()
            .filter(|f| f.status == "building")
            .map(|f| f.id.clone())
            .collect();
        for x in &others {
            self.halt(x, "hold");
        }
        self.s.paused = None;
        self.event(&format!("{fid}: started by you"));
        None
    }

    /// One of the board's moves on one task.
    pub(super) fn organise(&mut self, kind: &str, fid: &str, d: &Value) -> Refused {
        let st = self.f(fid).status.clone();
        let text = field(d, "text").trim().to_string();
        let step = field(d, "step");
        match kind {
            "start" => return self.start(fid, truthy(d.get("force"))),
            "queue" | "backlog" => return self.put(fid, kind == "queue", d["after"].as_str()),
            "redo" => return self.redo(fid, &step, &text),
            "mark" => return self.mark(fid, &step, &text),
            "unmark" => return self.unmark(fid, &step),
            "hold" => match st.as_str() {
                "building" => self.halt(fid, "hold"),
                "ready" | "waiting" => {
                    let f = self.fm(fid);
                    (f.status, f.queued) = ("paused".into(), false);
                }
                _ => return no(format!("{fid} is not running or waiting to run.")),
            },
            "delete"
                if st == "building"
                    || self.f(fid).landing() && self.current.as_deref() == Some(fid) =>
            {
                self.halt(fid, "delete");
            }
            "delete" if st != "deleted" => {
                let f = self.fm(fid);
                f.was_queued = std::mem::take(&mut f.queued);
                (f.was, f.status) = (Some(st), "deleted".into());
            }
            "approve" => {
                if !["built", "in_progress"].contains(&st.as_str()) {
                    return no(if ["merged", "already_done"].contains(&st.as_str()) {
                        format!("{fid} is already merged.")
                    } else {
                        format!("{fid} is not finished yet.")
                    });
                }
                let f = self.fm(fid);
                (f.before, f.status) = (Some(st), "approved".into());
                by_hand_now(f);
                self.event(&format!("{fid}: approved by you"));
            }
            "merged" => {
                if st != "approved" {
                    return no(if ["built", "in_progress"].contains(&st.as_str()) {
                        format!("Approve {fid} first.")
                    } else {
                        format!("{fid} is not approved yet.")
                    });
                }
                if self.f(fid).git.busy {
                    return no(format!("{fid} is being pushed. Wait a moment."));
                }
                let f = self.fm(fid);
                f.status = "merged".into();
                f.git.error.clear();
                by_hand_now(f);
                self.event(&format!("{fid}: marked by you as merged to development"));
            }
            // the Undo of a message: only the step it was shown for
            "reopen" if !field(d, "undo").is_empty() && field(d, "undo") != st => {
                return no(format!("{fid} has moved on since, so nothing was undone."));
            }
            "reopen" if ["approved", "merged"].contains(&st.as_str()) => {
                if self.f(fid).landing() {
                    return no(format!("{fid} is being merged. Wait a moment."));
                }
                let f = self.fm(fid);
                if f.git.busy {
                    return no(format!("{fid} is being pushed. Wait a moment."));
                }
                f.status = if st == "merged" {
                    "approved".into()
                } else {
                    f.before.clone().unwrap_or_else(|| "built".into())
                };
                self.event(&format!("{fid}: reopened by you"));
            }
            // where to wait for the user, and what to leave out
            "stops" => {
                let f = self.fm(fid);
                let pick = |key: &str, all: &[&str], old: &[String]| -> Vec<String> {
                    let want = if d.get(key).is_some() {
                        strings(d, key)
                    } else {
                        old.to_vec()
                    };
                    all.iter()
                        .filter(|x| want.iter().any(|y| y == *x))
                        .map(std::string::ToString::to_string)
                        .collect()
                };
                f.stops = pick("stops", &STOPS, &f.stops);
                f.skips = pick("skips", &["checks", "test"], &f.skips);
            }
            "input" => {
                let before = field(d, "before");
                if text.is_empty() || !MARKS.contains(&before.as_str()) {
                    return no("Type something first.");
                }
                self.add_input(fid, &before, &text);
                self.event(&format!("{fid}: you added input before the {before} step"));
            }
            "uninput" => {
                let id = field(d, "id");
                self.fm(fid)
                    .inputs
                    .retain(|x| x.id != id || !x.to.is_empty());
            }
            // its agents are still stopping: hold it instead. It may have finished meanwhile.
            "restore" if self.f(fid).skip.as_deref() == Some("delete") => {
                self.fm(fid).skip = Some("hold".into());
            }
            "restore" if st == "deleted" => {
                let f = self.fm(fid);
                f.status = f.was.clone().unwrap_or_else(|| "ready".into());
                f.queued = std::mem::take(&mut f.was_queued);
            }
            _ => {}
        }
        None
    }

    /// The tasks to wait for, as the page sent them: each once, and only those that exist.
    fn waits_in(&self, d: &Value) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut ids = strings(d, "depends_on");
        ids.retain(|i| self.s.features.contains_key(i) && seen.insert(i.clone()));
        ids
    }

    /// One task, or a list of them in `tasks`: all are added in their order, or none.
    /// A single task can come with `depends_on`.
    pub(super) fn add(&mut self, d: &Value) -> Refused {
        let list = d.get("tasks");
        let tasks = list.map_or(std::slice::from_ref(d), |t| {
            t.as_array().map_or(&[][..], Vec::as_slice)
        });
        if tasks.is_empty() {
            return no("Write at least one task.");
        }
        let titles: Vec<String> = tasks.iter().map(|t| title_of(&field(t, "title"))).collect();
        if let Some(i) = titles.iter().position(String::is_empty) {
            return no(if list.is_none() {
                "Give the task a title.".to_string()
            } else {
                format!("Task {} has no title, so nothing was added.", i + 1)
            });
        }
        let to = match field(d, "to").as_str() {
            "backlog" => "backlog",
            "start" if list.is_none() => "start",
            _ => "queue",
        };
        let waits = if list.is_none() {
            self.waits_in(d)
        } else {
            vec![]
        };
        // before anything is created: a refused start must not leave a task behind
        if to == "start" && !self.open_waits(&waits, false).is_empty() {
            return no(
                "A task that waits for others cannot start now. Choose the queue or the backlog, or remove the waits.",
            );
        }
        let tier = field(d, "tier");
        let ids: Vec<String> = tasks
            .iter()
            .zip(&titles)
            .map(|(t, title)| self.create(title, &field(t, "text"), &tier))
            .collect();
        if !waits.is_empty() {
            self.fm(&ids[0]).depends_on = waits;
        }
        // one event for a list: only the last 200 are kept
        self.event(&match ids.as_slice() {
            [first, .., end] => format!("{} tasks added by you: {first} to {end}", ids.len()),
            _ => format!("{}: added by you: {}", ids[0], titles[0]),
        });
        let mut after: Option<&str> = None; // in the backlog each one goes behind the one before it
        for fid in &ids {
            let place = if to == "backlog" {
                json!({"after": after})
            } else {
                Value::Null
            };
            if let Some(why) = self.organise(to, fid, &place) {
                return Some(why);
            }
            after = Some(fid);
        }
        None
    }

    /// A new task at the end of the backlog. An unknown tier becomes the first one.
    pub(super) fn create(&mut self, title: &str, text: &str, tier: &str) -> String {
        let text = clean_lines(text);
        let n = 1 + self
            .s
            .features
            .keys()
            .filter_map(|i| i.strip_prefix("ADD-")?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        let (tier, stops) = {
            let cfg = self.ctx.cfg();
            (
                cfg.tiers
                    .iter()
                    .find(|t| *t == tier)
                    .unwrap_or(&cfg.tiers[0])
                    .clone(),
                cfg.stops.clone(),
            )
        };
        let fid = format!("ADD-{n:03}");
        self.s.features.insert(
            fid.clone(),
            Feature::new(&fid, title, &tier, &line_of(&fid, title, &text), &stops),
        );
        self.s.order.push(fid.clone());
        fid
    }

    /// Change a task's words, priority or waits: all of it, or nothing. What `d` leaves out stays.
    pub(super) fn edit(&mut self, fid: &str, d: &Value) -> Refused {
        let f = self.f(fid);
        if f.is(&["approved", "merged", "already_done", "deleted"]) {
            return no(format!("{fid} is finished, so it cannot be edited."));
        }

        // cleaned on both sides, so that saving what is there changes nothing
        let (old_title, old_text) = (title_of(&f.title), clean_lines(&panel::words(f)));
        let title = d
            .get("title")
            .map_or_else(|| old_title.clone(), |_| title_of(&field(d, "title")));
        let text = d
            .get("text")
            .map_or_else(|| old_text.clone(), |_| clean_lines(&field(d, "text")));
        if title.is_empty() {
            return no("Give the task a title.");
        }
        let reworded = title != old_title || text != old_text;
        if reworded && (f.env.is_some() || f.work.is_some() || f.status == "building") {
            return no(
                "Agents have read the title and text already, so those are fixed. Nothing was saved. To change what is built, use Request a change or add input before a step.",
            );
        }

        let tier = d
            .get("tier")
            .map(|_| field(d, "tier"))
            .filter(|t| *t != f.tier);
        if tier
            .as_ref()
            .is_some_and(|t| !self.ctx.cfg().tiers.contains(t))
        {
            return no("That priority does not exist.");
        }

        let waits = d
            .get("depends_on")
            .filter(|x| x.is_array())
            .map(|_| self.waits_in(d));
        let old: HashSet<&String> = f.depends_on.iter().collect();
        let waits = waits.filter(|w| w.iter().collect::<HashSet<_>>() != old);
        // only a new wait can close a circle, so removing one always works
        if let Some(w) = &waits {
            let added: Vec<&String> = w.iter().filter(|i| !old.contains(i)).collect();
            if self.leads_to(&added, fid) {
                return no("These tasks would wait for each other, so none of them could start.");
            }
        }

        if !reworded && tier.is_none() && waits.is_none() {
            return None;
        }
        let f = self.fm(fid);
        if reworded {
            f.line = line_of(fid, &title, &text);
            f.slug = slugify(fid, &title);
            f.title = title;
        }
        if let Some(tier) = tier {
            f.tier = tier;
        }
        if let Some(waits) = waits {
            f.depends_on = waits;
        }
        self.event(&format!("{fid}: edited by you"));
        None
    }

    // ---- the user's words on a task ----
    pub(super) fn answer_gate(&mut self, fid: &str, ok: bool, text: &str) -> Refused {
        let f = self.fm(fid);
        let status = f.status.clone();
        let Some(g) = f.gate.as_mut().filter(|g| g.answer.is_none()) else {
            return no(format!("{fid} is not waiting for your OK."));
        };
        g.answer = Some(if ok { "ok" } else { "change" }.into());
        g.text = text.into();
        let step = g.step.clone();
        if ok && !text.is_empty() {
            // approved with a remark: the next step hears it
            let next = MARKS
                .iter()
                .skip_while(|x| **x != step)
                .nth(1)
                .unwrap_or(&"test");
            self.add_input(fid, next, text);
        }
        if status == "waiting" && self.open_questions(fid).next().is_none() {
            let f = self.fm(fid);
            (f.status, f.queued) = ("ready".into(), true);
            self.place(fid, Some(""));
        }
        self.event(&if ok {
            format!("{fid}: you approved the {step}")
        } else {
            format!("{fid}: you asked for changes to the {step}")
        });
        None
    }

    /// Feedback on a feature: finished ones get another round, running ones hear it straight away.
    /// Otherwise it goes with a summary that waits, joins the change round that is not planned yet,
    /// is left for an agent that still reads its mail, or waits for the next round. A task that has
    /// not begun gets it as a note.
    pub(super) fn revise(&mut self, fid: &str, text: &str) {
        if self.f(fid).status == "building" {
            let keys: Vec<super::Key> = self
                .live
                .keys()
                .filter(|k| {
                    k.0 == fid && !k.1.starts_with("tester") && !k.1.starts_with("reviewer")
                })
                .cloned()
                .collect();
            let sent = keys
                .iter()
                .filter(|k| self.send(k, &format!("Message from the user: {text}")))
                .count();
            if sent > 0 {
                return;
            }
        }
        if self.f(fid).waiting().is_some() {
            self.answer_gate(fid, false, text);
            return;
        }
        let hears = self.hears(fid);
        let f = self.fm(fid);
        let unplanned = f.round > 0 && f.plan(f.round).is_none();
        // once the planner's step has begun, the text it was given is fixed
        let begun = f.pending.contains_key(&format!("plan-{}", f.round));
        let joins = unplanned && !begun && !f.next_round && f.is(&["ready", "paused", "waiting"]);
        if let Some(last) = f.feedback.last_mut().filter(|_| joins) {
            join(last, text);
        } else if let Some(agent) = hears {
            f.mail.entry(agent.into()).or_default().push(text.into());
        } else if f.is(&[
            "built", "failed", "building", "paused", "ready", "approved", "waiting",
        ]) && (f.steps.contains_key("spec")
            || f.status == "building" && f.agents.contains_key("brainstorm"))
        {
            // the planner is given only the last text, so what waits for one round is one text
            let lined_up = f.next_round || f.status == "failed" && unplanned;
            match f.feedback.last_mut().filter(|_| lined_up) {
                Some(last) => join(last, text),
                None => f.feedback.push(text.into()),
            }
            f.next_round = true; // a running or paused feature takes this up once it is built
            if f.is(&["built", "failed", "approved"]) {
                self.start_round(fid);
            }
        } else {
            f.note = format!("{}\nUser: {text}", f.note).trim().into();
        }
    }

    /// The agent that reads its mail before it goes on, so that no other round is needed.
    fn hears(&self, fid: &str) -> Option<&'static str> {
        let f = self.f(fid);
        // a summary that was sent back and is not reworked yet
        let back = f
            .gate
            .as_ref()
            .filter(|g| g.answer.as_deref() == Some("change"))
            .and_then(|g| match g.step.as_str() {
                "brainstorm" => Some(("brainstorm", format!("spec-{}", g.n + 1))),
                "plan" => Some(("planner", format!("plan-{}-{}", f.round, g.n + 1))),
                _ => None,
            });
        let sent_back = back.is_some();
        let (agent, step) = match back {
            Some(x) => x,
            None if f.round == 0 && !f.steps.contains_key("spec") => ("brainstorm", "spec".into()),
            None if f.plan(f.round).is_none() => ("planner", format!("plan-{}", f.round)),
            None => return None,
        };
        let brainstorm = agent == "brainstorm";
        if brainstorm && !f.agents.contains_key(agent) {
            return None; // not begun: its first prompt has the note
        }
        let begun = f.pending.contains_key(&step);
        // its answers have not been sent to it yet
        let asks = self
            .s
            .questions
            .iter()
            .any(|q| q.feature == fid && q.agent == agent && panel::open(&q.state));
        match f.status.as_str() {
            "ready" | "paused" | "waiting" => brainstorm || sent_back || asks || !begun,
            "building" => asks || !begun,
            "failed" => !f.steps.contains_key("spec"),
            _ => false,
        }
        .then_some(agent)
    }

    /// Do a finished step, and everything after it, again. Code already written stays; the agents continue from it.
    fn redo(&mut self, fid: &str, step: &str, text: &str) -> Refused {
        let f = self.fm(fid);
        let r = f.round;
        if f.status == "building" {
            return no(format!("{fid} is being built. Pause it first."));
        }
        let Some(i) = MARKS.iter().position(|x| *x == step).filter(|_| {
            f.is(&["built", "failed", "paused", "waiting", "ready", "skipped"]) && f.env.is_some()
        }) else {
            return no("That step cannot be done again now.");
        };
        if step == "brainstorm" && r > 0 {
            return no(
                "This task has already had a change round. Use 'Request a change' on its page instead.",
            );
        }
        let later = &MARKS[i..];
        let gone: Vec<String> = later.iter().flat_map(|s| records(s, r)).collect();
        f.steps.retain(|k, _| !belongs(k, &gone));
        f.pending.retain(|k, _| !belongs(k, &gone));
        let keys: Vec<String> = later.iter().map(|s| format!("{r}-{s}")).collect();
        f.passed
            .retain(|k| !keys.iter().any(|x| Some(x.as_str()) == k.split('#').next()));
        f.marked.retain(|k, _| !keys.contains(k));
        f.gate = None;
        if let Some(land) = f.land.as_mut() {
            land.again();
        }
        f.from = Some(From {
            step: step.into(),
            at: now(),
        });
        (f.status, f.queued, f.skip) = ("ready".into(), true, None);
        self.open_questions(fid)
            .for_each(|q| q.state = "dropped".into());
        if !text.is_empty() {
            self.add_input(fid, step, text);
        }
        self.try_failed.remove(fid);
        self.adopt(fid);
        self.place(fid, Some(""));
        self.event(&format!("{fid}: you sent it back to the {step}"));
        None
    }
}

/// Add the user's words to a text that waits to be read, on a line of their own.
fn join(to: &mut String, text: &str) {
    to.push('\n');
    to.push_str(text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_keeps_its_lines_and_indentation() {
        for (typed, kept) in [
            ("in  blue ", "in blue"),
            ("- one\n- two\n- three", "- one\n- two\n- three"),
            (
                "\n \n  - one  \r\n    -  two\r\n\r\nlast\n\n",
                "- one\n    - two\n\nlast",
            ),
            ("a\n\t- b", "a\n\t- b"),
            (" \n\t\n", ""),
        ] {
            assert_eq!(clean_lines(typed), kept, "{typed:?}");
            assert_eq!(clean_lines(kept), kept, "cleaned twice: {typed:?}");
        }
    }
}
