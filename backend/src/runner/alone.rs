//! Auto mode: what Midas does by itself while the user is away. It decides and finds work; it never approves, pushes or merges a result.
use std::sync::Arc;

use serde_json::{Value, json};
use tracing::warn;

use super::agents::Job;
use super::choose::{Refused, title_of};
use super::{Core, Go, Halt, Runner};
use crate::util::{field, head, list, now, short_hash, truthy};

/// Ideas asked for at a time: few enough that the next batch can build on what these taught.
const BATCH: usize = 5;
/// After a round without ideas, or one that failed, wait this long. Otherwise an idle program would keep paying for the same answer.
const REST: f64 = 3600.0;
const MOST: u64 = 50;

/// What to do when no task is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Own {
    Findings,
    Ideas,
}

/// A finding without its numbers, so that the same one is not raised again when it grows from 6% to 7%.
fn mark(tip: &Value) -> String {
    let words: String = field(tip, "title")
        .chars()
        .filter(|c| c.is_alphabetic() || *c == ' ')
        .collect();
    let words: Vec<&str> = words
        .split_whitespace()
        .map(|w| w.trim_end_matches('s'))
        .collect();
    short_hash(&format!("{} {}", field(tip, "kind"), words.join(" ")), 10)
}

impl Runner {
    /// Look for work of its own. False: there is none now.
    pub(super) fn find_work(self: &Arc<Self>) -> Go<bool> {
        self.count(); // the findings must be there before the first look at them
        let tips = self.found().tips.clone();
        let own = {
            let c = self.lock();
            c.own_work(&tips)
        };
        match own {
            None => Ok(false),
            Some(Own::Findings) => {
                self.lock().raise(&tips);
                Ok(true)
            }
            Some(Own::Ideas) => {
                let done = self.ideas();
                let mut c = self.lock();
                c.fresh_agents("QUEUE"); // each batch looks at the project afresh, with a budget of its own
                let found = match done {
                    Ok(n) => n > 0,
                    Err(Halt::Stopped) => return Err(Halt::Stopped),
                    Err(_) if c.stopping => return Err(Halt::Stopped),
                    Err(e) => {
                        c.s.questions.retain(|q| q.feature != "QUEUE"); // no task is behind them
                        warn!(why = ?e, "no new ideas");
                        c.event("Auto mode: looking for new ideas did not work this time");
                        false
                    }
                };
                if !found {
                    c.rest_until = now() + REST;
                }
                c.save();
                Ok(found)
            }
        }
    }

    /// Ask an agent for new tasks, and put them in the queue. Says how many.
    fn ideas(self: &Arc<Self>) -> Go<usize> {
        std::fs::create_dir_all(self.ctx.features.join("QUEUE"))?;
        let (key, most) = {
            let mut c = self.lock();
            let most = BATCH.min(c.room());
            let all: Vec<Value> =
                c.s.features
                    .values()
                    .map(|f| json!({"id": f.id, "title": f.title, "status": f.status, "what": head(&f.line, 400)}))
                    .collect();
            let work = c.f("QUEUE").work();
            std::fs::create_dir_all(&work)?;
            std::fs::write(
                work.join("tasks.json"),
                serde_json::to_vec_pretty(&all).unwrap_or_default(),
            )?;
            // the count of finished rounds names this one, so a restart carries on with the same
            let n = c
                .f("QUEUE")
                .steps
                .keys()
                .filter(|k| k.starts_with("ideas-"))
                .count();
            c.say("thinking of new tasks (Opus)");
            (format!("ideas-{n}"), most)
        };
        let tiers = json!(self.ctx.cfg().tiers).to_string();
        let more = [("most", most.to_string()), ("tiers", tiers)];
        let prompt = self.fill("ideas", "QUEUE", &more)?;
        let out = self.step(
            "QUEUE",
            Job::opus(
                &key,
                "ideas",
                prompt,
                r#""ideas": the list described below"#,
            ),
        )?;
        let mut c = self.lock();
        let mut n = 0;
        for x in list(&out, "ideas") {
            let title = title_of(&field(x, "title"));
            let same = |f: &crate::state::Feature| f.title.to_lowercase() == title.to_lowercase();
            if n == most || title.is_empty() || c.s.features.values().any(same) {
                continue;
            }
            let text = field(x, "text");
            c.own_task(&title, head(&text, 2000), &field(x, "tier"), "ideas");
            n += 1;
        }
        c.event(&match n {
            0 => "Auto mode: nothing new is worth building now".to_string(),
            1 => "Auto mode: added 1 idea to the queue".to_string(),
            n => format!("Auto mode: added {n} ideas to the queue"),
        });
        Ok(n)
    }
}

impl Core {
    /// How many more tasks Midas may add before the user has dealt with the earlier ones.
    fn room(&self) -> usize {
        let open = self
            .s
            .features
            .values()
            .filter(|f| f.made.is_some() && !self.landed(&f.id))
            .count();
        self.s.auto_mode.most.saturating_sub(open)
    }

    /// Auto mode is ready to add tasks, but the user has too many of them to look at.
    pub(super) fn crowded(&self) -> bool {
        let a = &self.s.auto_mode;
        a.on && (a.findings || a.ideas) && self.room() == 0
    }

    fn own_work(&self, tips: &[Value]) -> Option<Own> {
        let a = &self.s.auto_mode;
        if !a.on || self.room() == 0 {
            return None;
        }
        if a.findings && tips.iter().any(|t| !a.raised.contains(&mark(t))) {
            return Some(Own::Findings);
        }
        (a.ideas && now() >= self.rest_until).then_some(Own::Ideas)
    }

    /// One task for all new findings: they are mended in the same few files, so apart they would be in each other's way.
    fn raise(&mut self, tips: &[Value]) {
        let fresh: Vec<&Value> = tips
            .iter()
            .filter(|t| !self.s.auto_mode.raised.contains(&mark(t)))
            .collect();
        let found: Vec<String> = fresh
            .iter()
            .enumerate()
            .map(|(i, t)| {
                format!(
                    "({}) {}. {} Advice: {}",
                    i + 1,
                    field(t, "title"),
                    field(t, "detail"),
                    field(t, "tip")
                )
            })
            .collect();
        let text = format!(
            "Midas counted what its own agents did on this project and found this worth improving. Find the cause of each and mend it where it lies: in what the agents read (prompts, documents, how the code is laid out) or in the program. Never loosen a safety rule or a limit to make a number look better, and leave out what this project cannot change or what is no fault, saying why. {}",
            found.join(" ")
        );
        let marks: Vec<String> = fresh.iter().map(|t| mark(t)).collect();
        self.own_task(
            "Mend what Midas found worth improving",
            &text,
            "",
            "findings",
        );
        self.s.auto_mode.raised.extend(marks);
        self.save();
    }

    fn own_task(&mut self, title: &str, text: &str, tier: &str, made: &str) {
        let fid = self.create(title, text, tier);
        let f = self.fm(&fid);
        (f.made, f.queued) = (Some(made.into()), true);
        self.event(&format!("{fid}: added by auto mode: {title}"));
    }

    /// In auto mode the brainstorm needs no OK. True: the wait of this task has been answered.
    pub(super) fn go_ahead(&mut self, fid: &str) -> bool {
        if !self.s.auto_mode.decides() {
            return false;
        }
        let Some(g) = self
            .fm(fid)
            .gate
            .as_mut()
            .filter(|g| g.answer.is_none() && g.step == "brainstorm")
        else {
            return false;
        };
        g.answer = Some("ok".into());
        self.event(&format!("{fid}: auto mode went on after the brainstorm"));
        true
    }

    /// Tasks that were set aside until the user's OK can go on when auto mode is turned on.
    pub(super) fn release(&mut self) {
        let ids: Vec<String> = self
            .ordered()
            .filter(|f| f.status == "waiting")
            .map(|f| f.id.clone())
            .collect();
        for id in ids {
            if self.go_ahead(&id) && self.open_questions(&id).next().is_none() {
                let f = self.fm(&id);
                (f.status, f.queued) = ("ready".into(), true);
            }
        }
    }

    /// Change auto mode. What is not named stays as it is.
    pub(super) fn set_auto_mode(&mut self, d: &Value) -> Refused {
        let most = match d.get("most") {
            None => None,
            Some(x) => match x.as_u64().filter(|n| (1..=MOST).contains(n)) {
                Some(n) => usize::try_from(n).ok(),
                None => return Some(format!("Give a whole number from 1 to {MOST}.")),
            },
        };
        let a = &mut self.s.auto_mode;
        let was = a.on;
        for (key, field) in [
            ("on", &mut a.on),
            ("decide", &mut a.decide),
            ("findings", &mut a.findings),
            ("ideas", &mut a.ideas),
        ] {
            if d.get(key).is_some() {
                *field = truthy(d.get(key));
            }
        }
        a.most = most.unwrap_or(a.most);
        let on = a.on;
        self.rest_until = 0.0; // asked for something new, so look again at once
        if was != on {
            self.event(if on {
                "Auto mode turned on by you"
            } else {
                "Auto mode turned off by you"
            });
        }
        self.release();
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finding_is_the_same_when_only_its_numbers_change() {
        let tip =
            |title: &str| mark(&json!({"kind": "redundant", "title": title, "task": "ADD-1"}));
        assert_eq!(
            tip("The planner opened the same files again and again on 1 task"),
            tip("The planner opened the same files again and again on 4 tasks")
        );
        assert_ne!(
            tip("6% of the tester's commands failed"),
            tip("6% of the planner's commands failed")
        );
    }
}
