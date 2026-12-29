//! Steps the user did themselves.
use indexmap::IndexMap;
use serde_json::{Value, json};

use super::choose::Refused;
use super::{Core, MARKS, belongs, records, untested};
use crate::envs::{Failures, Files};
use crate::panel;
use crate::state::{Before, Feature, From, Mark};
use crate::util::{field, merged, now};

/// Steps that are not done, skipped or marked yet, from the given one on.
fn left(f: &Feature, from: usize) -> Vec<&'static str> {
    MARKS[from..]
        .iter()
        .copied()
        .filter(|s| !f.skips.iter().any(|x| x == s) && f.mark(s).is_none())
        .collect()
}

fn index(step: &str) -> usize {
    MARKS.iter().position(|x| *x == step).unwrap_or(0)
}

/// Where the result of a step is kept, if marking it has to fill one in.
fn record(step: &str, r: usize) -> Option<String> {
    match step {
        "brainstorm" => Some("spec".into()),
        "plan" => Some(format!("plan-{r}")),
        _ => None,
    }
}

impl Core {
    /// Why not now, and otherwise for each step every step that is marked along with it: earlier unfinished ones always go too.
    pub fn markable(&self, fid: &str) -> (&'static str, IndexMap<&'static str, Vec<&'static str>>) {
        let f = self.f(fid);
        let (at, mut out) = (panel::place(f), IndexMap::new());
        if !f.is(&[
            "ready", "building", "paused", "waiting", "failed", "skipped",
        ]) || at == "review"
        {
            return ("", out);
        }
        if self.current.as_deref() == Some(fid) {
            return ("Pause the task to mark a step as done.", out);
        }
        if f.git.busy {
            return ("It is being pushed. Wait a moment.", out);
        }
        let free = left(f, index(at).max(usize::from(f.round > 0)));
        let empty = f
            .plan(f.round)
            .is_some_and(|p| panel::planned(p).is_empty()); // the planner found nothing to build
        for (i, s) in free.iter().enumerate() {
            if ["build", "checks", "test"].contains(s) && !f.here() {
                break;
            }
            let mut with = free[..=i].to_vec();
            if *s == "plan" && empty && free.contains(&"build") && f.env.is_some() {
                with.push("build");
            }
            out.insert(*s, with);
        }
        ("", out)
    }

    /// The user did this step. Nothing is started; the agents go on from the next step when the task runs again.
    pub(super) fn mark(&mut self, fid: &str, step: &str, text: &str) -> Refused {
        let (why, can) = self.markable(fid);
        let Some(all) = can.get(step) else {
            return Some(
                if why.is_empty() {
                    "This step cannot be marked as done now."
                } else {
                    why
                }
                .into(),
            );
        };
        let f = self.f(fid);
        let (r, old, was) = (f.round, f.result.clone(), f.status.clone());
        let empty = step == "plan" && all.contains(&"build");
        let last = all.last().copied().unwrap_or(step);
        let rest = left(f, index(last) + 1);
        let same = empty && old.is_some();
        // Looked up before anything is changed: if git cannot answer, the task stays as it was.
        let files = match &f.env {
            Some(e) if rest.is_empty() && !same => match self.ws.changed(e, true) {
                Ok(x) => x,
                Err(e) => return Some(e.0),
            },
            _ => Files::default(),
        };
        let ids = self.ctx.project.repos.iter();
        let every: Vec<Value> = ids
            .map(|r| json!({"lane": format!("{}-1", r.id), "repo": r.key}))
            .collect();
        let f = self.fm(fid);
        for s in all {
            let key = format!("{r}-{s}");
            let mut m = Mark {
                at: now(),
                text: if *s == step {
                    text.into()
                } else {
                    String::new()
                },
                passed: f.passed.contains(&key),
                old: None,
                result: None,
            };
            if let Some(k) = record(s, r) {
                let had = f.steps.get(&k).cloned();
                let new = if *s == "brainstorm" {
                    let build = had.as_ref().is_some_and(|x| field(x, "verdict") == "build");
                    (!build).then(|| {
                        merged(
                            merged(
                                json!({"status": "done"}),
                                had.clone().unwrap_or(Value::Null),
                            ),
                            json!({"verdict": "build"}),
                        )
                    })
                } else {
                    // builders need something to start from
                    had.is_none()
                        .then(|| json!({"status": "done", "waves": [every]}))
                };
                if let Some(new) = new {
                    m.old = Some(had.unwrap_or(Value::Null));
                    f.steps.insert(k, new);
                }
            }
            if !m.passed {
                f.passed.push(key.clone());
            }
            f.marked.insert(key, m);
            let names = records(s, r);
            f.pending.retain(|k, _| !belongs(k, &names));
        }
        if f.gate
            .as_ref()
            .is_some_and(|g| all.contains(&g.step.as_str()))
        {
            f.gate = None;
        }
        self.open_questions(fid)
            .for_each(|q| q.state = "dropped".into());
        self.adopt(fid); // they may have committed what they did
        if was == "failed" {
            self.fresh_agents(fid);
        }
        let f = self.fm(fid);
        if ["failed", "waiting", "skipped"].contains(&was.as_str()) {
            (f.status, f.queued) = ("paused".into(), false);
        }
        if was == "failed" {
            f.note.clear();
        }
        self.event(&format!("{fid}: you marked {} as done", all.join(" and ")));
        let f = self.fm(fid);
        f.from = Some(From {
            step: rest.first().unwrap_or(&"test").to_string(),
            at: now(),
        });
        if !rest.is_empty() {
            return None;
        }
        if let Some(m) = f.marked.get_mut(&format!("{r}-{last}")) {
            m.result = Some(Before { was: old });
        }
        if same {
            self.unchanged(fid);
        } else {
            let tested = untested(f);
            if let Err(e) = self.finish(fid, &Failures::new(), &tested, &files) {
                return Some(format!("{e:?}"));
            }
        }
        // one that is to be merged stays queued, or the loop would not pick it
        if self.f(fid).status == "built" {
            self.fm(fid).queued = false;
        }
        if self.f(fid).next_round {
            self.start_round(fid);
        }
        None
    }

    /// Undo is possible until something has run since.
    pub fn unmarkable(&self, fid: &str, step: &str) -> bool {
        let f = self.f(fid);
        self.current.as_deref() != Some(fid)
            && f.is(&[
                "ready", "building", "paused", "waiting", "failed", "skipped", "built",
            ])
            && f.mark(step)
                .is_some_and(|m| !f.trail.iter().any(|t| t.at > m.at))
    }

    pub(super) fn unmark(&mut self, fid: &str, step: &str) -> Refused {
        if !self.unmarkable(fid, step) {
            return Some("Work has gone on since then. Use 'Do this step again' instead.".into());
        }
        let f = self.fm(fid);
        let r = f.round;
        for s in &MARKS[index(step)..] {
            let key = format!("{r}-{s}");
            let Some(m) = f.marked.shift_remove(&key) else {
                continue;
            };
            if let (Some(k), Some(old)) = (record(s, r), m.old) {
                if old.is_null() {
                    f.steps.shift_remove(&k);
                } else {
                    f.steps.insert(k, old);
                }
            }
            if !m.passed {
                f.passed.retain(|x| *x != key);
            }
            if let Some(b) = m.result {
                f.result = b.was;
            }
        }
        let landing = f.landing();
        if let Some(land) = f.land.as_mut() {
            land.again();
        }
        if f.status == "built" || landing {
            f.status = "paused".into();
        }
        f.from = Some(From {
            step: step.into(),
            at: now(),
        });
        self.event(&format!("{fid}: you took back that {step} is done"));
        None
    }

    /// What an agent must know about steps that no agent did.
    pub fn by_hand(&self, fid: &str) -> String {
        let f = self.f(fid);
        if f.marked.is_empty() {
            return String::new();
        }
        let said: Vec<String> = f
            .marked
            .iter()
            .map(|(k, m)| {
                let (round, step) = k.split_once('-').unwrap_or(("0", k));
                let round = if round == "0" {
                    String::new()
                } else {
                    format!(" (change round {round})")
                };
                format!(
                    "- {step}{round}{}",
                    if m.text.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", m.text)
                    }
                )
            })
            .collect();
        format!(
            "\n\nThe user did these steps themselves:\n{}\nTheir documents may be missing, and the branch may hold work that no agent did. Look at what is there before you rely on it, and do not redo it. \
             Where a brief or plan is missing, work from the requirement, for your own repo only, and change nothing if nothing is needed: {}",
            said.join("\n"),
            f.line
        )
    }
}
