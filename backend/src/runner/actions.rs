//! What the page can do. Each action returns the reason if it is not possible.
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Stdio;
use std::sync::Arc;

use serde_json::{Value, json};

use super::choose::Refused;
use super::{Dev, Held, IDLE, Runner};
use crate::config::{DEV, TRY};
use crate::envs::{Services, StartError};
use crate::os;
use crate::process::{EnvError, Proc, Res, detach};
use crate::services;
use crate::util::{capital, field, head, now, strings, tail, truthy, which};

/// Work on the user's services: whether it worked, and what was said.
type Job = Box<dyn FnOnce() -> Res<(bool, String)> + Send>;

const NOT_NOW: &str = "That is not possible right now.";
const BEING_PUSHED: &str = "It is being pushed. Wait a moment.";
/// The longest notes a task keeps, in characters. The box on the page stops at the same number.
const MEMO_MAX: usize = 20_000;

impl Runner {
    pub fn action(self: &Arc<Self>, d: &Value) -> Result<Refused, String> {
        if field(d, "action") == "include" {
            return Ok(self.include(&strings(d, "ids"))); // reads a file, so it takes the lock itself
        }
        let mut c = self.lock();
        let why = self.act(&mut c, d)?;
        if why.is_none() {
            c.save();
            c.report();
        }
        Ok(why)
    }

    fn act(self: &Arc<Self>, c: &mut Held, d: &Value) -> Result<Refused, String> {
        let kind = field(d, "action");
        let text = field(d, "text").trim().to_string();
        let task = Some(field(d, "feature")).filter(|i| c.s.features.contains_key(i));
        match (kind.as_str(), task.as_deref()) {
            ("pause", _) => c.pause("you pressed Pause", true),
            ("resume", _) => {
                let was = c.s.paused.take();
                let force = truthy(d.get("force"));
                if force {
                    c.s.limit.ignore_until = Some(c.s.limit.until());
                    c.s.limit.until = Some(0.0);
                }
                if let Some(a) = &mut c.s.away {
                    a.try_now();
                }
                // *Try now* while nothing is paused resumes nothing
                if was.is_some() || force {
                    c.event(if was.as_deref() == Some(IDLE) {
                        "Building started by you"
                    } else {
                        "Resumed"
                    });
                }
            }
            ("stop" | "quit", _) => {
                c.resume = false;
                c.relaunch = kind == "stop"; // stopped: the agents end but the menu stays. quit: everything closes
                c.event(if kind == "stop" {
                    "Building stopped by you"
                } else {
                    "Midas closed by you"
                });
                let me = self.clone();
                std::thread::spawn(move || me.shutdown());
            }
            ("answer", _) if !text.is_empty() => {
                if let Some(why) = answered_question(c, &field(d, "id"), &text)? {
                    return Ok(Some(why));
                }
            }
            ("message", Some(f)) if !text.is_empty() => {
                let agent = d["agent"].as_str().ok_or("no agent was named")?.to_string();
                let key = (f.to_string(), agent.clone());
                let now = c.send(&key, &format!("Message from the user: {text}"));
                if !now {
                    if !c.f(f).is(&["building", "ready", "paused", "waiting"]) {
                        return Ok(Some("This task is finished, so its agents are gone. Use 'Request a change' on its page instead.".into()));
                    }
                    c.fm(f).mail.entry(agent).or_default().push(text.clone());
                }
                c.log(
                    &key,
                    format!(
                        "You: {text}{}",
                        if now {
                            ""
                        } else {
                            " (it reads this when it next starts)"
                        }
                    ),
                );
            }
            ("ok" | "change", Some(f)) => {
                if kind == "change" && text.is_empty() {
                    return Ok(Some("Say what should change.".into()));
                }
                if let Some(why) = c.answer_gate(f, kind == "ok", &text) {
                    return Ok(Some(why));
                }
                if truthy(d.get("resume")) && c.s.paused.take().is_some() {
                    c.event("Building started by you");
                }
            }
            ("explain", Some(f)) => {
                if text.is_empty() {
                    return Ok(Some("Type your question.".into()));
                }
                let agent = Some(field(d, "agent"))
                    .filter(|x| !x.is_empty())
                    .unwrap_or_else(|| "reader".into());
                return Ok(self.explain(c, f, &agent, &text));
            }
            ("unask", Some(f)) => {
                if let Some(p) = c.asking.get(f).cloned().flatten() {
                    if let Some(x) = c.fm(f).asks.last_mut() {
                        x.error = "You cancelled this question.".into();
                    }
                    end(p);
                }
            }
            ("seen", Some(f)) => c
                .fm(f)
                .asks
                .iter_mut()
                .for_each(|x| x.seen |= x.state != "working"),
            ("commit", Some(f)) => {
                let why = c.commit(f, &d["repos"]);
                c.save(); // one repo may have worked
                c.report();
                return Ok(why);
            }
            ("undo", Some(f)) => return Ok(c.undo(f, &field(d, "repo"), &field(d, "sha"))),
            ("push", Some(f)) => {
                let why = self.push(c, f, &d["shas"]);
                if why.is_none() && !text.is_empty() {
                    c.fm(f).git.advice = text;
                }
                return Ok(why);
            }
            ("push-stop", Some(f)) => return Ok(c.stop_push(f)),
            ("draft", Some(f)) => return Ok(self.draft(c, f, &d["repos"])),
            ("memo", Some(f)) => {
                // as typed, so not the trimmed `text`
                let Some(memo) = d["text"].as_str() else {
                    return Ok(Some(NOT_NOW.into()));
                };
                if memo.chars().count() > MEMO_MAX {
                    return Ok(Some("Your notes can be at most 20,000 characters.".into()));
                }
                c.fm(f).memo = memo.into();
            }
            ("retry", _) => {
                c.save();
                if let Some(u) = &c.s.unsaved {
                    return Ok(Some(format!("It still cannot be saved. {}", u.reason)));
                }
            }
            ("land", Some(f)) => {
                if let Some(why) = c.set_land(f, d) {
                    return Ok(Some(why));
                }
            }
            ("alerts", _) => c.s.alerts = truthy(d.get("on")),
            ("spare-seen", _) => c.s.recovered = None,
            ("settings", _) => match self.ctx.change(&d["values"]) {
                Err(why) => return Ok(Some(why)),
                Ok(names) if names.is_empty() => {}
                Ok(names) => c.event(&format!("Settings changed by you: {}", names.join(", "))),
            },
            ("auto", _) => c.s.auto = truthy(d.get("on")),
            ("auto_mode", _) => return Ok(c.set_auto_mode(d)),
            ("daily", _) => {
                let (day, cost) = self.found().today();
                return Ok(c.set_daily(d, &day, cost));
            }
            ("revise", Some(f)) if !text.is_empty() => {
                if c.f(f).git.busy {
                    // a push may be merging in its folder
                    return Ok(Some(BEING_PUSHED.into()));
                }
                c.revise(f, &text);
            }
            ("next", Some(f)) => return Ok(c.organise("queue", f, &json!({"after": ""}))),
            (
                "start" | "queue" | "backlog" | "hold" | "delete" | "restore" | "approve"
                | "reopen" | "merged" | "stops" | "input" | "uninput" | "redo" | "mark" | "unmark",
                _,
            ) => {
                let mut ids = strings(d, "features");
                if ids.is_empty() {
                    ids.extend(task.clone());
                }
                ids.retain(|i| c.s.features.contains_key(i));
                let one = |f: &String| {
                    let why = c.organise(&kind, f, d);
                    if kind == "merged" && why.is_none() {
                        self.slim_later(c, f);
                    }
                    why
                };
                let why: Vec<String> = ids.iter().filter_map(one).collect();
                c.save(); // some of them may have moved
                c.report();
                return Ok(Some(why.join(" ")).filter(|x| !x.is_empty()));
            }
            ("add", _) => return Ok(c.add(d)),
            ("edit", Some(f)) => return Ok(c.edit(f, d)),
            // skipping one that is being merged turns that off
            ("skip", Some(f)) if c.f(f).landing() => c.halt(f, "skip"),
            ("skip", Some(f)) => match c.f(f).status.as_str() {
                "building" => c.halt(f, "skip"),
                "ready" | "waiting" => c.fm(f).status = "skipped".into(),
                _ => {}
            },
            ("services" | "act" | "switch", f) => return Ok(self.manage(c, &kind, d, f)),
            ("open", f) => return Ok(self.open(c, &field(d, "what"), f)),
            ("try", Some(f)) if c.f(f).env.is_some() && !self.ctx.project.services.is_empty() => {
                return Ok(self.try_it(c, f));
            }
            ("untry", _) => {
                if let Some((_, stack)) = c.trying.take() {
                    std::thread::spawn(move || stack.stop());
                }
            }
            _ => return Ok(Some(NOT_NOW.into())),
        }
        Ok(None)
    }

    // ---- the user's own services ----
    /// Start, stop, migrate or switch in the background; the page shows progress.
    fn manage(self: &Arc<Self>, c: &mut Held, kind: &str, d: &Value, fid: Option<&str>) -> Refused {
        let no = |x: &str| Some(x.to_string());
        if let Some(busy) = &c.dev.busy {
            return Some(format!("Wait a moment: {}.", busy.to_lowercase()));
        }
        let cur = c.active().cloned();
        let me = self.clone();
        let (job, busy, ok): (Job, String, String) = match kind {
            "services" => {
                let (act, target) = (
                    field(d, "do"),
                    Some(field(d, "target"))
                        .filter(|x| !x.is_empty())
                        .unwrap_or_else(|| "all".into()),
                );
                let services = &self.ctx.project.services;
                let (which, what): (Vec<String>, String) = if target == "all" {
                    let ids = services.iter().map(|s| s.id.clone()).collect();
                    (ids, "all services".into())
                } else if let Some(s) = self.ctx.project.service(&target) {
                    (vec![s.id.clone()], s.name.clone())
                } else {
                    return no("That is not possible.");
                };
                let (doing, done) = match act.as_str() {
                    "start" => ("Starting", "started"),
                    "stop" => ("Stopping", "stopped"),
                    "restart" => ("Restarting", "restarted"),
                    _ => return no("That is not possible."),
                };
                (
                    Box::new(move || services::control(&me.ctx, cur.as_ref(), &act, &which)),
                    format!("{doing} {what}"),
                    format!("{} {done}", capital(&what)),
                )
            }
            "act" => {
                let id = field(d, "id");
                let Some(a) = self
                    .ctx
                    .project
                    .actions
                    .iter()
                    .find(|a| a.id == id)
                    .cloned()
                else {
                    return no("That is not possible.");
                };
                let name = a.name.clone();
                (
                    Box::new(move || services::act(&me.ctx, cur.as_ref(), &a)),
                    format!("Running \"{name}\""),
                    format!("\"{name}\" was run"),
                )
            }
            _ => {
                let f = fid.map(|x| c.f(x).clone());
                if truthy(d.get("feature")) && f.as_ref().is_none_or(|f| f.env.is_none()) {
                    return no("This task has no branch yet.");
                }
                if f.as_ref().is_some_and(|f| f.status == "building") {
                    return no("Agents are changing this branch right now. Pause the task first.");
                }
                if f.as_ref()
                    .is_some_and(|f| !services::runnable(&self.ctx, f))
                {
                    return no(
                        "This branch's copied dependencies were removed after it was merged, so it can no longer be run from here.",
                    );
                }
                if f.as_ref().map(|f| &f.id) == cur.as_ref().map(|f| &f.id) {
                    return no("You are already on it.");
                }
                let name = f
                    .as_ref()
                    .and_then(|f| f.env.as_ref())
                    .map_or("your own checkout".into(), |e| e.branch.clone());
                (
                    Box::new(move || me.switch(cur.as_ref(), f.as_ref())),
                    format!("Switching to {name}"),
                    format!("Switched to {name}"),
                )
            }
        };
        c.dev.busy = Some(busy.clone());
        let me = self.clone();
        std::thread::spawn(move || {
            let (good, text) = job().unwrap_or_else(|e| (false, e.0));
            let mut c = me.lock();
            let what = if good {
                ok.clone()
            } else {
                format!("{busy} did not work")
            };
            c.dev = Dev {
                busy: None,
                last: Some(
                    json!({"ok": good, "what": what, "text": tail(&text, 6000), "at": now()}),
                ),
            };
            c.event(&if good {
                format!("{ok} by you")
            } else {
                let mut low = busy;
                low.get_mut(..1)
                    .into_iter()
                    .for_each(str::make_ascii_lowercase);
                format!("Could not finish: {low}. See Services")
            });
        });
        None
    }

    /// Run the user's services from another branch's folder. No checkout is touched; what was running is started again.
    fn switch(
        &self,
        old: Option<&crate::state::Feature>,
        new: Option<&crate::state::Feature>,
    ) -> Res<(bool, String)> {
        // before anything is stopped
        if let Some(f) = new
            && let Some(env) = &f.env
        {
            self.restore(&f.id, env)?;
        }
        let all = self.ctx.project.services.iter();
        let was: Vec<String> = all
            .filter(|s| services::alive(&self.ctx, old, s))
            .map(|s| s.id.clone())
            .collect();
        let (good, text) = services::control(&self.ctx, old, "stop", &was)?;
        if !good {
            return Ok((
                false,
                text + "\nSome services did not stop, so nothing was switched.",
            ));
        }
        {
            let mut c = self.lock();
            c.s.active = new.map(|f| f.id.clone());
            c.save();
        }
        if was.is_empty() {
            return Ok((
                true,
                text + "\nNo services were running. Start them when you need them.",
            ));
        }
        let (good, more) = services::control(&self.ctx, new, "start", &was)?;
        Ok((good, format!("{text}\n{more}")))
    }

    fn open(&self, c: &Held, what: &str, fid: Option<&str>) -> Refused {
        let f = fid
            .map(|x| c.f(x))
            .filter(|f| f.env.is_some())
            .or_else(|| c.active());
        let folder = self.ctx.place(f);
        let page = |slot| {
            let port = self.ctx.project.front().and_then(|s| s.port_in(slot))?;
            which(&self.ctx.tools.open)?;
            let at = format!("http://localhost:{port}");
            Some(os::open(&self.ctx.tools.open, &at))
        };
        let (name, cmd) = match what {
            "editor" => ("A code editor", os::editor(&folder)),
            "terminal" => ("A terminal", os::terminal(&folder)),
            "app" => ("The app", page(DEV)),
            "try" => ("The app", page(TRY)),
            _ => (what, None),
        };
        let Some(mut run) = cmd else {
            return Some(format!("{name} is not available on this computer."));
        };
        run.stdout(Stdio::null()).stderr(Stdio::null());
        detach(run).err().map(|e| format!("{name}: {e}"))
    }

    /// Refuses a second start: all try-outs share the same ports.
    fn try_it(self: &Arc<Self>, c: &mut Held, fid: &str) -> Refused {
        if let Some((id, _)) = &c.starting {
            return Some(if id == fid {
                "It is starting already.".into()
            } else {
                format!("{id} is starting now. Wait until it is ready.")
            });
        }
        let (me, id) = (self.clone(), fid.to_string());
        // It waits for the lock that is held here, so it cannot be done before it is noted.
        if let Err(e) = std::thread::Builder::new().spawn(move || me.try_build(&id)) {
            return Some(format!("It could not be started: {e}."));
        }
        let round = c.f(fid).round;
        c.starting = Some((fid.into(), round));
        c.try_failed.remove(fid);
        None
    }

    /// Ends the try-out that runs and starts this task's.
    fn start_try(&self, fid: &str) -> Result<Arc<dyn Services>, StartError> {
        let old = {
            let mut c = self.lock();
            let old = c.trying.take();
            c.event(&format!("{fid}: starting it for you"));
            old
        };
        if let Some((_, stack)) = old {
            stack.stop();
        }
        let env = self
            .read(fid, |f| f.env.clone())
            .ok_or_else(|| EnvError("This task has no folder of its own.".into()))?;
        self.restore(fid, &env)?;
        self.ws.stack(&env, TRY)
    }

    fn try_build(&self, fid: &str) {
        // whatever happens, "starting" has to end
        let started = catch_unwind(AssertUnwindSafe(|| self.start_try(fid))).unwrap_or_else(|_| {
            Err(EnvError("Midas stopped in the middle of starting it.".into()).into())
        });
        let mut c = self.lock();
        let begun = c.starting.take();
        match started {
            Ok(stack) => {
                let web = stack.front();
                if c.stopping {
                    drop(c);
                    return stack.stop();
                }
                c.trying = Some((fid.into(), stack));
                c.event(&match web {
                    Some(port) => format!("{fid}: open http://localhost:{port}"),
                    None => format!("{fid}: its services run now"),
                });
            }
            Err(e) => {
                let why = e.to_string();
                let f = c.f(fid);
                // not kept when the task has moved on meanwhile
                if f.is(&["built", "approved"]) && begun.is_some_and(|(_, round)| round == f.round)
                {
                    c.try_failed
                        .insert(fid.into(), json!({"text": why, "at": now()}));
                }
                let first = head(why.lines().next().unwrap_or_default(), 200);
                c.event(&format!(
                    "{fid}: could not start ({})",
                    first.trim_end_matches([':', '.'])
                ));
            }
        }
    }
}

fn end(p: Arc<Proc>) {
    std::thread::spawn(move || p.kill());
}

/// Take the user's answer to a question. A refusal changes nothing.
fn answered_question(c: &mut Held, id: &str, text: &str) -> Result<Refused, String> {
    let state = &mut c.s; // the question is changed while its task is looked at
    let q = state
        .questions
        .iter_mut()
        .find(|q| q.id == id)
        .ok_or("that question is not there any more")?;
    if q.state == "dropped" {
        return Ok(Some(
            "That question was dropped, so it needs no answer any more.".into(),
        ));
    }
    // an answer that was given already is changed, not given for the first time
    if ["auto", "answered"].contains(&q.state.as_str()) {
        let changeable = [
            "ready", "waiting", "building", "paused", "built", "failed", "approved",
        ];
        let Some(f) = state.features.get(&q.feature).filter(|f| f.is(&changeable)) else {
            return Ok(Some(
                "This task is finished or not being built here, so its answers cannot be changed any more."
                    .into(),
            ));
        };
        if f.git.busy {
            return Ok(Some(BEING_PUSHED.into()));
        }
        if q.answer.as_deref() == Some(text) {
            return Ok(Some(
                "That is already the answer, so nothing was changed.".into(),
            ));
        }
    }
    let was = std::mem::replace(&mut q.state, "answered".into());
    q.answer = Some(text.into());
    let (fid, question) = (q.feature.clone(), q.question.clone());
    if c.s.features.contains_key(&fid) {
        if was == "parked"
            && c.f(&fid).status == "waiting"
            && c.open_questions(&fid).next().is_none()
        {
            let f = c.fm(&fid);
            (f.status, f.queued) = ("ready".into(), true);
            c.place(&fid, Some(""));
        } else if ["auto", "answered"].contains(&was.as_str()) {
            c.revise(
                &fid,
                &format!("Changed decision. Question: {question} New answer: {text}"),
            );
        }
    }
    c.event(&format!("{fid}: you answered a question"));
    Ok(None)
}
