//! The loop: takes tasks one at a time through brainstorm, plan, build, checks and testing.
//!
//! `Core` is everything that changes, behind one lock. Its methods never wait. `Runner` holds the lock only for short moments,
//! so the page keeps answering while agents, checks and git are busy.
mod actions;
mod agents;
mod alone;
mod build;
mod choose;
mod copies;
mod craft;
mod daily;
mod explain;
mod land;
mod listed;
mod marks;
mod report;
mod saving;
mod settle;
mod sleep;

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tracing::{error, warn};

use crate::away::Away;
use crate::config::{Ctx, TRY};
use crate::conflict;
use crate::ended::{Ended, from_claude_code};
use crate::envs::{Files, Services};
use crate::panel;
use crate::process::{EnvError, Proc, hold};
use crate::re;
use crate::spare;
use crate::state::{
    Feature, Question, State, Stop, Trail, Unsaved, event_task, keep_newest, stage_step,
};
use crate::times;
use crate::usage::{Found, Task, Usage};
use crate::util::{self, clock, now, truthy};
use crate::workspace::Workspace;
use sleep::Clocks;

pub const IDLE: &str = "Building is stopped";
/// Steps the user can mark as done.
pub const MARKS: [&str; 5] = ["brainstorm", "plan", "build", "checks", "test"];
/// After these the program can wait for the user's OK.
const STOPS: [&str; 4] = ["brainstorm", "plan", "build", "checks"];
const NO_LANES: &str = "the plan has no lanes to build";
/// How long after a failed save it is tried again: quick enough to seem automatic, rare enough to cost nothing.
const RETRY: Duration = Duration::from_secs(10);
/// How often the spare copy of the task list is renewed. Shorter loses less, and reads the list more often.
const SPARE: Duration = Duration::from_secs(300);

/// Why a task did not go on.
#[derive(Debug)]
pub enum Halt {
    /// The program is ending.
    Stopped,
    /// The user stopped this task.
    Skipped,
    /// It waits for the user; other work goes on.
    Parked,
    Budget,
    Failed(String),
}
pub type Go<T> = Result<T, Halt>;

impl From<EnvError> for Halt {
    fn from(e: EnvError) -> Self {
        Halt::Failed(e.0)
    }
}
impl From<std::io::Error> for Halt {
    fn from(e: std::io::Error) -> Self {
        Halt::Failed(e.to_string())
    }
}
impl From<String> for Halt {
    fn from(e: String) -> Self {
        Halt::Failed(e)
    }
}

/// `Feature::skip` while the user stops a push.
const PUSH: &str = "push";

/// A task and one of its agents.
pub type Key = (String, String);

/// The user's own services: what is being done to them, and how the last thing went.
#[derive(Default)]
struct Dev {
    busy: Option<String>,
    last: Option<Value>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each says one thing of its own, and any of them can be true together"
)]
pub struct Core {
    ctx: Arc<Ctx>,
    ws: Arc<dyn Workspace>,
    wake: Arc<Condvar>,
    pub s: State,
    procs: HashMap<Key, Arc<Proc>>,
    /// Agents that can hear a message now.
    pub live: HashMap<Key, bool>,
    pub logs: panel::Logs,
    /// The process answering the user's question, or writing a draft, by task.
    pub asking: HashMap<String, Option<Arc<Proc>>>,
    stack: Option<Arc<dyn Services>>,
    /// The task opened with Try it.
    trying: Option<(String, Arc<dyn Services>)>,
    /// The task that Try it is starting now, and its change round at that moment.
    starting: Option<(String, usize)>,
    /// Why a task could not be started with Try it: `text` and `at`. Gone with its next start or round.
    try_failed: HashMap<String, Value>,
    pub stopping: bool,
    pub relaunch: bool,
    /// Start again with building on: Midas replaced itself in the middle of its work.
    pub resume: bool,
    /// The task the loop is inside right now.
    pub current: Option<String>,
    /// The first run is putting the list in order.
    ordering: bool,
    dev: Dev,
    pub phase: String,
    built_now: usize,
    fail_streak: usize,
    /// Shows how long the computer slept.
    pub clocks: Clocks,
    /// When each running agent last said something.
    pub heard: HashMap<Key, f64>,
    /// Auto mode looks for new ideas again after this.
    rest_until: f64,
}

pub struct Runner {
    pub ctx: Arc<Ctx>,
    ws: Arc<dyn Workspace>,
    wake: Arc<Condvar>,
    core: Mutex<Core>,
    usage: Mutex<Usage>,
    found: RwLock<Arc<Found>>,
    /// An agent does one thing at a time.
    turns: Mutex<HashMap<Key, Arc<Mutex<()>>>>,
    pub token: String,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("phase", &self.phase)
            .field("current", &self.current)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Runner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("ctx", &self.ctx)
            .finish_non_exhaustive()
    }
}

impl Runner {
    pub fn new(ctx: Arc<Ctx>, ws: Arc<dyn Workspace>, idle: bool) -> Result<Arc<Runner>, String> {
        let (s, recovered) = spare::open(&ctx)?;
        let wake = Arc::new(Condvar::new());
        let mut core = Core {
            ctx: ctx.clone(),
            ws: ws.clone(),
            wake: wake.clone(),
            s,
            procs: HashMap::new(),
            live: HashMap::new(),
            logs: HashMap::new(),
            asking: HashMap::new(),
            stack: None,
            trying: None,
            starting: None,
            try_failed: HashMap::new(),
            stopping: false,
            relaunch: false,
            resume: false,
            current: None,
            ordering: false,
            dev: Dev::default(),
            phase: if idle { "stopped" } else { "starting" }.into(),
            built_now: 0,
            fail_streak: 0,
            clocks: Clocks::read(),
            heard: HashMap::new(),
            rest_until: 0.0,
        };
        core.s.project = ctx.project.clone();
        for env in core.s.features.values_mut().filter_map(|f| f.env.as_mut()) {
            if env.from.is_empty() {
                // written by an earlier version
                let all = ctx.project.repos.iter();
                env.from = all.map(|r| (r.key.clone(), r.base.clone())).collect();
            }
        }
        core.s.paused = idle.then(|| IDLE.into());
        core.recover();
        if let Some(x) = recovered {
            let made = util::local(x.copy).format("%Y-%m-%d %H:%M");
            let why = x.file.as_ref().map_or_else(
                || "The task list was missing.".to_string(),
                |file| format!("The damaged file is {file}."),
            );
            // "Program" first, so that History labels the line as the program's
            core.note(&format!(
                "Program went on from the spare copy of the task list, made on {made}. {why}"
            ));
            core.s.recovered = Some(x);
            core.save();
        }
        // Stop starts the program again; open windows keep working with the same token.
        let token = ctx
            .token
            .clone()
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| util::random_hex(16));
        Ok(Arc::new(Runner {
            usage: Mutex::new(Usage::new(ctx.project.clone())),
            ctx,
            ws,
            wake,
            core: Mutex::new(core),
            found: RwLock::default(),
            turns: Mutex::default(),
            token,
        }))
    }

    pub fn lock(&self) -> Held<'_> {
        let mut c = Held(hold(&self.core));
        c.slept(); // before anything is checked against a time
        c
    }

    /// Look at one task.
    pub fn read<T>(&self, fid: &str, f: impl FnOnce(&Feature) -> T) -> T {
        f(self.lock().f(fid))
    }

    /// Wait until something changes, for at most this long.
    fn nap<'a>(&self, c: Held<'a>, limit: Duration) -> Held<'a> {
        let mut c = Held(
            self.wake
                .wait_timeout(c.0, limit)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0,
        );
        c.slept();
        c
    }

    /// Every agent turn passes here: stop, skip, pause, usage limits, the user's daily spending limit, a task list
    /// that cannot be saved and Claude out of reach.
    fn gate(&self, fid: Option<&str>) -> Go<()> {
        self.wait_until_open(fid, true)
    }

    /// The program's own steps pass here. They use no AI, so a pause or a usage limit does not hold them.
    fn savable(&self, fid: &str) -> Go<()> {
        self.wait_until_open(Some(fid), false)
    }

    /// Wait until the way is open, or the task is stopped. Time spent waiting is not the step's own.
    /// `ai`: what comes next uses Claude, so a pause and the limits hold it too.
    fn wait_until_open(&self, fid: Option<&str>, ai: bool) -> Go<()> {
        let (mut since, mut counted) = (None, false);
        let mut c = self.lock();
        loop {
            // Before the stop below, so that the wait is also booked when the task ends during it.
            if let (Some(since), Some(fid)) = (since, fid) {
                c.hold_up(fid, since);
            }
            c.halted_now(fid)?;
            let open = c.s.unsaved.is_none()
                && (!ai
                    || c.s.paused.is_none()
                        && now() >= c.s.limit.until()
                        && !c.s.away.as_ref().is_some_and(Away::waits));
            if open {
                if ai && !counted && c.s.limit.daily.is_some() {
                    drop(c); // reading the logs must not hold up the page
                    self.watch_day();
                    counted = true;
                    c = self.lock();
                    continue;
                }
                return Ok(());
            }
            counted = false; // more may have been spent while it waited
            since.get_or_insert_with(now);
            // Short, so that the step's time on the page stands still.
            c = self.nap(c, Duration::from_secs(1));
        }
    }

    fn cancelled(&self, fid: &str) -> bool {
        self.lock().halted_now(Some(fid)).is_err()
    }

    // ---- main loop ----
    pub fn run(self: &Arc<Self>) {
        let why = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.work())) {
            Ok(Err(Halt::Stopped) | Ok(())) => return,
            Ok(Err(Halt::Failed(e))) => e,
            Ok(Err(e)) => format!("{e:?}"),
            Err(p) => panicked(&*p),
        };
        error!(%why, "the loop ended");
        self.lock().pause(
            &format!(
                "Midas hit a problem and stopped: {}. Restart it to continue.",
                util::head(&why, 300)
            ),
            false,
        );
    }

    fn work(self: &Arc<Self>) -> Go<()> {
        self.gate(None)?;
        if self
            .lock()
            .s
            .triage
            .as_ref()
            .is_none_or(|t| t.steps.is_empty())
        {
            // its result is saved before its tasks are added: offer nothing in between
            self.lock().ordering = true;
            self.triage()?;
            self.lock().ordering = false;
        }
        loop {
            self.gate(None)?;
            let mut c = self.lock();
            let cap = self.ctx.cfg().max_features_per_run.filter(|x| *x > 0); // limits what the program picks itself, not what the user queued
            let (full, auto) = (cap.is_some_and(|n| c.built_now >= n), c.s.auto);
            c.release();
            if let Some(fid) = c.next_feature(auto && !full) {
                drop(c);
                self.one(&fid)?;
                continue;
            }
            if c.s.auto_mode.on && !full {
                drop(c);
                if self.find_work()? {
                    continue;
                }
                c = self.lock();
            }
            c.phase = if c.full() {
                format!(
                    "waiting: {} summaries need your OK before more tasks are brainstormed",
                    c.undecided()
                )
            } else if full {
                format!(
                    "done: reached the limit of {} feature(s) for this run. Change it in Settings. Tasks you queue still run",
                    cap.unwrap_or(0)
                )
            } else if c.crowded() {
                format!(
                    "waiting: {} tasks that auto mode added are not merged yet. Review some, or raise the number in Settings",
                    c.s.auto_mode.most
                )
            } else if !auto {
                "waiting: the queue is empty and the backlog is set not to run by itself".into()
            } else {
                "waiting: nothing can be built until you review, merge or answer something".into()
            };
            c.s.away = None; // nothing is left that would try again
            c.stand_still(auto && !full);
            c.report();
            drop(self.nap(c, Duration::from_secs(10)));
        }
    }

    fn one(self: &Arc<Self>, fid: &str) -> Go<()> {
        let (landing, queued) = {
            let mut c = self.lock();
            let f = c.f(fid);
            let (landing, queued) = (f.landing(), f.queued);
            if !(f.is(&["ready", "building"]) || landing && f.status == "merged") {
                return Ok(()); // moved by the user a moment ago
            }
            c.current = Some(fid.into());
            (landing, queued)
        };
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if landing {
                self.land(fid)
            } else {
                self.build(fid)
            }
        }))
        .unwrap_or_else(|p| Err(Halt::Failed(panicked(&*p))));
        let mut c = self.lock();
        let mut out = Ok(());
        match done {
            Ok(()) => {
                c.fail_streak = 0;
                // counted once, when its build ends
                let built = c.f(fid).status == "built";
                if !landing && (built || c.f(fid).landing()) {
                    c.built_now += usize::from(!queued || c.f(fid).made.is_some());
                    if built {
                        c.fm(fid).queued = false;
                    }
                }
            }
            Err(Halt::Parked) => {
                c.fm(fid).status = "waiting".into();
                c.event(&format!("{fid}: set aside until you answer. Moving on."));
            }
            Err(Halt::Stopped) => out = Err(Halt::Stopped),
            Err(Halt::Skipped) => c.halted(fid),
            Err(_) if c.stopping => out = Err(Halt::Stopped),
            Err(_) if c.f(fid).skip.is_some() => c.halted(fid), // it broke because it was being stopped
            Err(e) if landing => {
                let why = match e {
                    Halt::Budget => format!(
                        "The review stopped at its spending limit of ${:.2} before it finished. Try again, or raise review_budget_usd in config.json.",
                        self.ctx.cfg().review_budget_usd
                    ),
                    Halt::Failed(x) if !x.is_empty() => util::head(&x, 4000).into(),
                    _ => "It stopped without a reason.".into(),
                };
                c.stop_land(fid, &why);
            }
            Err(e) => {
                let note = match e {
                    Halt::Budget => "stopped at its budget".to_string(),
                    Halt::Failed(x) if !x.is_empty() => util::tail(&x, 600).into(),
                    _ => "it stopped without a reason".into(),
                };
                let f = c.fm(fid);
                (f.status, f.queued, f.note) = ("failed".into(), false, note);
                let (stage, note, title) = (
                    f.stage.clone(),
                    util::head(&f.note, 200).to_string(),
                    f.title.clone(),
                );
                c.event(&format!("{fid}: failed during {stage}. {note}"));
                c.alert(&format!(
                    "{fid} {title}: failed. Look at it and try again, or drop it."
                ));
                c.fail_streak += 1;
                if c.fail_streak >= 3 {
                    c.fail_streak = 0;
                    c.pause(
                        "Three features failed in a row. Look at the report, then press Resume.",
                        false,
                    );
                }
            }
        }
        if let Some(stack) = c.stack.take() {
            drop(c);
            stack.stop();
            c = self.lock();
        }
        c.current = None;
        let f = c.fm(fid);
        close_trail(f);
        if landing {
            f.git.busy = false;
        }
        if f.skip.take().as_deref() == Some("delete") {
            f.was = Some(std::mem::replace(&mut f.status, "deleted".into())); // asked for just as it finished
            f.was_queued = std::mem::take(&mut f.queued);
        }
        // a task that failed in its brainstorm has no brief for a change round yet
        let failed = f.status == "failed" && f.steps.contains_key("spec");
        if f.next_round && (failed || f.status == "built" || landing && f.status == "approved") {
            c.start_round(fid);
        }
        c.save();
        c.report();
        out
    }

    /// End everything this program started.
    pub fn shutdown(&self) {
        let (procs, stacks) = {
            let mut c = self.lock();
            if std::mem::replace(&mut c.stopping, true) {
                return;
            }
            self.wake.notify_all();
            let procs: Vec<Arc<Proc>> = c
                .procs
                .values()
                .cloned()
                .chain(c.asking.values().flatten().cloned())
                .chain(self.ctx.checks_running())
                .collect();
            (
                procs,
                [c.stack.clone(), c.trying.as_ref().map(|t| t.1.clone())],
            )
        };
        end_all(procs);
        stacks.into_iter().flatten().for_each(|s| s.stop());
    }

    // ---- what the page reads ----
    /// The task the user's services run (or None for their own checkouts), and the task opened with Try it.
    pub fn running(&self) -> (Option<Feature>, Option<Feature>) {
        let c = self.lock();
        (
            c.active().cloned(),
            c.trying
                .as_ref()
                .and_then(|t| c.s.features.get(&t.0))
                .cloned(),
        )
    }

    fn found(&self) -> Arc<Found> {
        self.found
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn view(&self) -> Value {
        use crate::services;
        let items = self.listed(); // reads a file, so before any lock
        let ctx = &self.ctx;
        let cur = self.lock().active().cloned();
        let dev = json!({"services": services::status(ctx, cur.as_ref()), "branches": services::branches(ctx, cur.as_ref()), "active": cur.as_ref().map(|f| &f.id), "folder": ctx.place(cur.as_ref())});
        let found = self.found();
        // copied, so that the settings are free again before the main lock is taken (see `Ctx::cfg`)
        let (tiers, max_features) = {
            let cfg = ctx.cfg();
            (cfg.tiers.clone(), cfg.max_features_per_run)
        };
        let c = self.lock();
        let dev = util::merged(json!({"busy": c.dev.busy, "last": c.dev.last}), dev);
        let fs: Vec<Value> = c
            .ordered()
            .map(|f| {
                json!({"id": f.id, "title": f.title, "tier": f.tier, "status": f.status, "stage": f.stage, "note": f.note, "round": f.round, "result": f.result, "work": f.work, "queued": f.queued, "since": f.since, "made": f.made,
                    "stops": f.stops, "skips": f.skips, "git": {"busy": f.git.busy, "doing": f.git.doing, "since": f.git.since, "last": f.git.last, "clash": f.git.clash, "sum": f.git.sum, "failed": !f.git.error.is_empty()}, "text": panel::words(f), "stopping": f.skip.is_some(),
                    "gate": f.gate.as_ref().map(|g| &g.step), "tokens": found.totals.get(&f.id).map_or(0, |t| t.tokens), "runnable": f.env.is_some() && services::runnable(ctx, f), "try_failed": c.try_failed.get(&f.id),
                    "land": f.land.as_ref().map(|l| json!({"on": l.on, "going": l.going, "step": l.step, "stop": l.stop})),
                    "branch": f.env.as_ref().map(|e| &e.branch), "ws": f.env.as_ref().map(|e| &e.ws), "waits": if f.status == "ready" { c.unmet(f) } else { vec![] }, "depends_on": f.depends_on, "cost": util::round(f.cost(), 2)})
            })
            .collect();
        let cur =
            c.s.features
                .values()
                .find(|f| f.status == "building")
                .or_else(|| {
                    c.s.triage
                        .as_ref()
                        .filter(|t| t.steps.is_empty() || !t.pending.is_empty())
                });
        let cap = max_features.filter(|n| {
            let mine = cur.is_some_and(|f| !f.queued && !f.landing());
            *n > 0 && c.built_now + usize::from(mine) >= *n
        });
        let offers: Vec<Value> = c
            .unlisted(&items)
            .into_iter()
            .map(|[id, title, tier, _]| json!({"id": id, "title": title, "tier": tier}))
            .collect();
        json!({"dev": dev, "idle": c.s.paused.as_deref() == Some(IDLE), "cap": cap, "auto": c.s.auto, "auto_mode": c.s.auto_mode, "tiers": tiers, "phase": c.phase, "paused": c.s.paused, "limit": c.s.limit, "away": c.s.away.as_ref().map(|a| json!({"why": a.why, "until": a.until})), "features": fs,
            "agents": cur.map_or(vec![], |f| panel::agents(f, &c.s, &c.logs)), "now": now(), "v": 8, "add_waits": true, "days": found.days(), "needs": panel::needs(&c.s), "alerts": c.s.alerts, "craft": c.s.craft.as_ref().map(|x| json!({"name": x.name, "kind": x.kind, "state": x.state, "n": x.wishes.len()})),
            "current": cur.filter(|f| f.id != "QUEUE").map(panel::progress), "eta": cur.filter(|f| f.id != "QUEUE").and_then(|f| times::eta(f, &c.s)).map(util::whole), "events": c.s.events[c.s.events.len().saturating_sub(200)..], "try": c.trying.as_ref().map(|t| &t.0), "starting": c.starting.as_ref().map(|x| &x.0), "try_port": ctx.project.front().and_then(|s| s.port_in(TRY)), "project": self.about(), "offers": offers})
    }

    /// What the page needs to know about the project.
    fn about(&self) -> Value {
        let p = &self.ctx.project;
        let mut out = json!({"name": p.name, "root": self.ctx.root, "repos": p.repos.iter().map(|r| json!({"key": r.key, "id": r.id, "name": r.name})).collect::<Vec<_>>(), "base": p.base(), "server": p.server_name(), "after_merge": !p.after_merge.is_empty(),
            "actions": p.actions.iter().map(|a| json!({"id": a.id, "name": a.name, "ask": a.ask})).collect::<Vec<_>>(), "open": p.front().map(|s| &s.name), "accounts": !p.accounts.is_empty(), "requirements": p.requirements});
        // only in the demo: the page labels it
        if self.ctx.demo {
            out["demo"] = json!(true);
        }
        out
    }

    /// Everything the task screen shows.
    pub fn task(&self, fid: &str) -> Value {
        let found = self.found();
        let runs: Vec<_> = found.runs.iter().filter(|x| x.task == fid).collect();
        let (mut out, git) = {
            let c = self.lock();
            let f = c.f(fid);
            let mut out = panel::detail(f, &c.s, &c.logs, &runs);
            let (why, can) = c.markable(fid);
            out["mark"] = json!({"why": why, "can": can});
            for x in out["steps"].as_array_mut().into_iter().flatten() {
                let id = x["id"].as_str().unwrap_or("").to_string();
                if let Some(m) = f.mark(&id) {
                    (x["by"], x["said"], x["undo"]) =
                        (json!("you"), json!(m.text), json!(c.unmarkable(fid, &id)));
                }
            }
            (
                out,
                f.here() && !f.is(&["building", "ready", "merged", "deleted"]),
            )
        };
        let repos = git.then(|| self.look(fid));
        let c = self.lock();
        let g = &c.f(fid).git;
        out["git"] = repos.map_or(Value::Null, |r| json!({"repos": r, "landed": c.f(fid).landed(), "why": c.busy_git(fid, false), "whyPush": c.busy_git(fid, true), "busy": g.busy, "clash": g.clash, "error": g.error.get("push").map_or("", String::as_str)}));
        out
    }

    /// Every task's documents, for the search. Deleted tasks are left out.
    pub fn docs(&self) -> Value {
        // the lock is let go before the disk is read, so that a slow disk does not hold up the loop
        let tasks: Vec<Feature> = {
            let c = self.lock();
            c.ordered()
                .filter(|f| !f.is(&["deleted"]))
                .cloned()
                .collect()
        };
        tasks
            .iter()
            .map(|f| json!({"id": f.id, "docs": panel::documents(f)}))
            .collect()
    }

    pub fn usage_view(&self) -> Value {
        let (program, found) = (panel::program_runs(&self.lock().s), self.found());
        let mut steps = crate::usage::step_names();
        steps.extend(
            panel::PROGRAM
                .iter()
                .map(|(k, v)| (k.to_string(), json!(v))),
        );
        json!({"runs": found.runs.iter().chain(&program).collect::<Vec<_>>(), "tips": found.tips, "steps": steps, "home": self.ctx.home})
    }

    /// Read what the agents' logs say by now.
    pub fn count(&self) {
        let tasks: Vec<Task> = {
            let c = self.lock();
            c.s.features
                .values()
                .chain(&c.s.triage)
                .filter(|f| f.work.is_some())
                .map(|f| (f.id.clone(), f.work(), f.steps.keys().cloned().collect()))
                .chain([("SKILLS".into(), self.ctx.data.join("skills"), vec![])])
                .collect()
        };
        if let Some(new) = hold(&self.usage).refresh(&tasks) {
            *self
                .found
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(new);
        }
    }

    /// Renew the spare copy of the task list. False: a merge is being checked, so try again soon.
    ///
    /// # Errors
    /// `state.json` cannot be read, or the spare copy cannot be written.
    pub fn renew_spare(&self) -> Result<bool, String> {
        if self
            .lock()
            .s
            .features
            .values()
            .any(|f| f.git.back.is_some())
        {
            return Ok(false);
        }
        spare::renew(&self.ctx) // without the lock: it reads and waits for the disk
    }

    /// Keeps the counters and the git figures fresh. Runs in a thread of its own.
    pub fn watch(&self) {
        let mut looked = 0.0;
        let mut renewed: Option<Instant> = None;
        while !self.lock().stopping {
            self.lock().save_again();
            if renewed.is_none_or(|at| at.elapsed() >= SPARE) {
                let done = self.renew_spare().unwrap_or_else(|e| {
                    warn!(error = %e, "the spare copy of the task list was not renewed");
                    true // tried; the next time is soon enough
                });
                renewed = done.then(Instant::now);
            }
            if now() > looked + 60.0 {
                looked = now(); // the user may also commit in an editor or a terminal
                let ids: Vec<String> = self
                    .lock()
                    .s
                    .features
                    .values()
                    .filter(|f| f.is(&["built", "approved"]) && !f.git.busy && f.here())
                    .map(|f| f.id.clone())
                    .collect();
                for id in ids {
                    self.look(&id);
                }
            }
            self.watch_day();
            std::thread::sleep(Duration::from_secs(3));
        }
    }
}

fn panicked(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            p.downcast_ref::<&str>()
                .map(std::string::ToString::to_string)
        })
        .unwrap_or_else(|| "an internal error".into())
}

/// End several processes at the same time, and wait for it.
fn end_all(procs: Vec<Arc<Proc>>) {
    let all: Vec<_> = procs
        .into_iter()
        .map(|p| std::thread::spawn(move || p.kill()))
        .collect();
    for t in all {
        drop(t.join());
    }
}

fn close_trail(f: &mut Feature) {
    if let Some(t) = f.trail.last_mut() {
        t.end.get_or_insert_with(now);
    }
}

/// The lock on `Core`, so that `drop` and waiting read plainly.
pub struct Held<'a>(MutexGuard<'a, Core>);

impl std::fmt::Debug for Held<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Deref for Held<'_> {
    type Target = Core;
    fn deref(&self) -> &Core {
        &self.0
    }
}
impl DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut Core {
        &mut self.0
    }
}

impl Core {
    /// The task with this id, or the queue planner's own entry.
    ///
    /// # Panics
    /// If there is no such task: callers have looked it up already.
    #[expect(clippy::expect_used, reason = "a missing task here is a bug")]
    pub fn f(&self, fid: &str) -> &Feature {
        match fid {
            "QUEUE" => self
                .s
                .triage
                .as_ref()
                .expect("the queue planner has started"),
            _ => &self.s.features[fid],
        }
    }
    /// The task with this id, or the queue planner's own entry.
    ///
    /// # Panics
    /// If there is no such task: callers have looked it up already.
    #[expect(clippy::expect_used, reason = "a missing task here is a bug")]
    pub fn fm(&mut self, fid: &str) -> &mut Feature {
        match fid {
            "QUEUE" => self
                .s
                .triage
                .as_mut()
                .expect("the queue planner has started"),
            _ => &mut self.s.features[fid],
        }
    }
    fn ordered(&self) -> impl Iterator<Item = &Feature> {
        self.s.order.iter().filter_map(|i| self.s.features.get(i))
    }
    /// The feature the user's services run from, or None for the user's checkouts.
    fn active(&self) -> Option<&Feature> {
        self.s
            .active
            .as_ref()
            .and_then(|i| self.s.features.get(i))
            .filter(|f| f.env.is_some())
    }

    fn halted_now(&self, fid: Option<&str>) -> Go<()> {
        if self.stopping {
            return Err(Halt::Stopped);
        }
        if fid.is_some_and(|x| self.f(x).skip.is_some()) {
            return Err(Halt::Skipped);
        }
        Ok(())
    }

    /// Time held up since `from` is not the step's own. Agents that wait at the same time count once, through `held_to`.
    fn hold_up(&mut self, fid: &str, from: f64) {
        let Some(e) = self.fm(fid).trail.last_mut().filter(|e| e.end.is_none()) else {
            return;
        };
        let (start, end) = (from.max(e.at).max(e.held_to.unwrap_or(0.0)), now());
        if end > start {
            e.held = Some(e.held.unwrap_or(0.0) + end - start);
            e.held_to = Some(end);
        }
    }

    /// What was going on when the program ended cannot go on: say so, and let the user try again.
    fn recover(&mut self) {
        for f in self.s.features.values_mut() {
            for x in f.asks.iter_mut().filter(|x| x.state == "working") {
                (x.state, x.error) = (
                    "failed".into(),
                    "The program was stopped before the answer came. Ask again.".into(),
                );
            }
            // a merge that was being checked is taken back, and what it was made in is removed
            if let Some(env) = &f.env {
                if let Some(x) = f.git.back.take()
                    && let Err(e) = conflict::jump(env, &x.repo, &x.from, &x.to)
                {
                    warn!(task = f.id, error = %e, "an unfinished merge was not taken back");
                }
                if let Err(e) = conflict::clear(env) {
                    warn!(task = f.id, error = %e, "the folder of a merge was not removed");
                }
            }
            f.git.settled();
            if f.skip.as_deref() == Some(PUSH) {
                f.skip = None;
            }
            // a landing goes on by itself
            if std::mem::take(&mut f.git.busy) && !f.landing() {
                f.git.error = [("push".to_string(), "The program was stopped during the push. Push again; what is already there is not sent twice.".to_string())].into();
                if let Some(land) = f.land.as_mut().filter(|x| x.on && x.stop.is_none()) {
                    land.stop = Some(Stop {
                        step: "update".into(),
                        text: "The program was stopped during the push that this waited for. Try again.".into(),
                        at: now(),
                    });
                }
            }
            if f.git.draft.as_ref().is_some_and(|d| d.state == "working") {
                f.git.draft = None;
            }
        }
        if let Some(x) = self.s.craft.as_mut().filter(|x| x.working()) {
            x.state = "failed".into();
            if let Some(w) = x.wishes.last_mut() {
                w.error = "Midas was closed before it was done. Ask it to go on.".into();
            }
        }
        // An earlier version took a change that needs no code for a failure.
        let empty = |f: &&Feature| {
            f.status == "failed"
                && f.note == NO_LANES
                && f.round > 0
                && f.result.is_some()
                && f.plan(f.round)
                    .is_some_and(|p| p["waves"].as_array().is_some_and(Vec::is_empty))
        };
        let ids: Vec<String> = self
            .s
            .features
            .values()
            .filter(empty)
            .map(|f| f.id.clone())
            .collect();
        for id in ids {
            self.unchanged(&id);
        }
        let end = self.reply_by(); // nobody could reply while the program was off
        for q in self.s.questions.iter_mut().filter(|q| q.state == "open") {
            q.deadline = q.deadline.max(end);
        }
    }

    fn reply_by(&self) -> f64 {
        now() + self.ctx.cfg().reply_minutes * 60.0
    }

    // ---- state ----
    pub fn save(&mut self) {
        for f in self.s.features.values_mut().filter(|f| f.seen != f.status) {
            f.seen.clone_from(&f.status); // when each feature last changed status, for the board's order
            f.since = Some(now());
        }
        match self.write() {
            Err(e) => self.not_saved(&e),
            Ok(()) if self.s.unsaved.take().is_some() => {
                // "Program" first, so that Events labels the line as the program's
                self.note("Program saved the task list again");
                if let Err(e) = self.write() {
                    self.not_saved(&e); // so that the line is in the file too
                }
            }
            Ok(()) => {}
        }
        self.wake.notify_all();
    }

    fn write(&self) -> std::io::Result<()> {
        let content = serde_json::to_vec_pretty(&self.s)?;
        spare::replace(&self.ctx.state_tmp(), &self.ctx.state(), &content)
    }

    /// Keep why, for the card and the gate. The user is told once, not at every try.
    fn not_saved(&mut self, e: &std::io::Error) {
        let new = Unsaved::new(self.ctx.state(), e);
        let text = format!("The task list cannot be saved. {} {}", new.reason, new.fix);
        let file = new.file.display().to_string();
        // set before the alert, which counts the cards
        if self.s.unsaved.replace(new).is_none() {
            error!(%file, error = %e, "the task list was not saved");
            self.alert(&text);
        }
    }

    /// Try a failed save once more, when it is time: there may be no next change that would.
    fn save_again(&mut self) {
        if self
            .s
            .unsaved
            .as_ref()
            .is_some_and(|u| u.tried.elapsed() >= RETRY)
        {
            self.save();
        }
    }

    pub fn event(&mut self, text: &str) {
        self.note(text);
        self.save();
    }

    /// An event that is not saved yet.
    fn note(&mut self, text: &str) {
        let line = format!("{}  {text}", clock());
        println!("{line}");
        if let Some(f) = self.s.features.get_mut(event_task(text)) {
            f.events.push(line.clone());
            keep_newest(&mut f.events);
        }
        self.s.events.push(line);
        keep_newest(&mut self.s.events);
    }

    /// An event that is also what the loop is doing now.
    fn say(&mut self, text: &str) {
        self.phase = text.into();
        self.event(text);
    }

    /// A desktop notification, only for what cannot go on without the user.
    fn alert(&self, text: &str) {
        let n = panel::needs(&self.s)
            .iter()
            .filter(|x| x["now"] == true)
            .count();
        let text = if n > 1 {
            format!("{text}\n{n} things need you in all.")
        } else {
            text.into()
        };
        self.notify(text);
    }

    /// Put it on the desktop, if the user wants alerts.
    fn notify(&self, text: String) {
        if self.s.alerts {
            let ws = self.ws.clone();
            std::thread::spawn(move || ws.notify(&text));
        }
    }

    /// `mine`: the user pressed Pause, so there is nothing to tell them.
    pub fn pause(&mut self, why: &str, mine: bool) {
        self.s.paused = Some(why.into());
        self.event(&format!("Paused: {why}"));
        if !mine {
            self.alert(why);
        }
    }

    /// A run that began at `began` could not reach Claude: everything waits, and tries again later.
    fn unreachable(&mut self, began: f64, why: &str) {
        let (first, pace) = (self.s.away.is_none(), self.ctx.pace);
        self.s
            .away
            .get_or_insert_default()
            .failed(began, now(), why, pace);
        if first {
            self.event(&format!(
                "Claude cannot be reached: {}. Midas waits and tries again by itself.",
                why.trim_end_matches('.')
            ));
        }
    }

    /// Ends the wait if this line of a run that began at `began` shows that Claude answered.
    fn reached(&mut self, began: f64, line: &Value) {
        let answered = match line["type"].as_str() {
            Some("assistant") => !from_claude_code(line),
            Some("result") => Ended::of(line) != Some(Ended::Unreachable),
            _ => false,
        };
        if answered && self.s.away.as_ref().is_some_and(|a| a.ended_by(began)) {
            self.s.away = None;
            self.event("Claude answers again.");
        }
    }

    /// Remember what Claude says about its limits. True if it refused.
    pub fn note_limit(&mut self, info: &Value) -> bool {
        let none = serde_json::Map::new();
        let windows = info["unifiedWindows"].as_object().unwrap_or(&none);
        self.s.limit.usage = Some(
            windows
                .iter()
                .map(|(k, v)| (k.clone(), v["utilization"].as_f64()))
                .collect(),
        );
        let at = self.ctx.cfg().pause_at_usage;
        let full: Vec<&Value> = windows
            .values()
            .filter(|v| util::number(v, "utilization") >= at)
            .collect();
        let rejected = info["status"] == "rejected";
        if !rejected && now() < self.s.limit.ignore_until.unwrap_or(0.0) {
            return false;
        }
        if rejected || !full.is_empty() {
            let resets = full
                .iter()
                .filter_map(|v| v["resetsAt"].as_f64())
                .filter(|x| *x > 0.0)
                .reduce(f64::max);
            let until = resets
                .or(info["resetsAt"].as_f64().filter(|x| *x > 0.0))
                .unwrap_or_else(|| now() + 1800.0)
                + 60.0;
            if until > self.s.limit.until() + 60.0 {
                self.s.limit.until = Some(until);
                self.event(&format!(
                    "Claude usage is {}. Continuing at {}.",
                    if rejected {
                        "used up"
                    } else {
                        "nearly used up"
                    },
                    util::local(until).format("%d %b %H:%M")
                ));
            }
        }
        rejected
    }

    pub fn log(&mut self, key: &Key, text: String) {
        let all = self.logs.entry(key.clone()).or_default();
        all.push(text);
        let extra = all.len().saturating_sub(80);
        all.drain(..extra);
    }

    /// Give a message to a running agent; it reads it at its next step.
    pub fn send(&self, key: &Key, text: &str) -> bool {
        self.live.get(key) == Some(&true)
            && self.procs.get(key).is_some_and(|p| p.write(&said(text)))
    }

    /// Whether an agent's process is still there.
    pub fn working(&self) -> bool {
        !self.procs.is_empty()
    }

    fn stage(&mut self, fid: &str, text: &str) {
        let f = self.fm(fid);
        close_trail(f);
        f.stage = text.into();
        f.trail.push(Trail {
            step: stage_step(text).into(),
            text: text.into(),
            at: now(),
            end: None,
            held: None,
            held_to: None,
            bad: None,
        });
        let extra = f.trail.len().saturating_sub(200);
        f.trail.drain(..extra);
        self.say(&format!("{fid}: {text}"));
    }

    /// Questions of a task that still need an answer.
    fn open_questions<'a>(&'a mut self, fid: &'a str) -> impl Iterator<Item = &'a mut Question> {
        self.s
            .questions
            .iter_mut()
            .filter(move |q| q.feature == fid && panel::open(&q.state))
    }

    /// Before agents touch the task again: whatever is committed by now is where they start.
    fn adopt(&mut self, fid: &str) {
        let ws = self.ws.clone();
        let f = self.fm(fid);
        f.git.error.clear();
        if let Some(Err(e)) = f.env.as_mut().map(|env| ws.adopt(env)) {
            warn!(task = fid, error = %e, "commits made by hand were not taken over");
        }
    }

    // ---- how a task ends ----
    /// The user asked for a change and the planner found that no code has to change. The last results still hold; its answer goes to the user.
    fn unchanged(&mut self, fid: &str) {
        let f = self.fm(fid);
        let answer = f
            .plan(f.round)
            .map(|p| util::first(p, &["reply", "summary"]))
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| "Nothing had to change.".into());
        f.result = Some(util::merged(
            f.result.take().unwrap_or_else(|| json!({})),
            json!({"answer": answer}),
        ));
        (f.status, f.stage, f.note) = ("built".into(), String::new(), String::new());
        let merge = f.land.as_ref().is_some_and(|x| x.on) && !f.next_round;
        self.s.stood_still = false;
        self.event(&format!(
            "{fid}: your change needed no code. Read the planner's answer, then review the task"
        ));
        if merge {
            self.begin_land(fid);
        }
    }

    /// Every step is behind it: write down how it went and hand it to the user.
    fn finish(
        &mut self,
        fid: &str,
        left: &crate::envs::Failures,
        tested: &Value,
        files: &Files,
    ) -> Go<()> {
        let (commit, ws) = (self.ctx.cfg().local_commits, self.ws.clone());
        let f = self.fm(fid);
        let by: Vec<&str> = ["checks", "test"]
            .into_iter()
            .filter(|s| f.mark(s).is_some())
            .collect();
        let checks: serde_json::Map<String, Value> = left
            .iter()
            .map(|(k, v)| (k.clone(), json!(v[..v.len().min(5)])))
            .collect();
        let ok = left.is_empty()
            && util::number(tested, "failed") <= 0.0
            && !truthy(tested.get("incomplete"));
        let mut result = json!({"checks": checks, "test": tested, "files": files, "finished": clock(), "by": by});
        if by.contains(&"checks") || f.skips.iter().any(|x| x == "checks") {
            result["unchecked"] = json!(true);
        }
        f.result = Some(result);
        let title = f.title.clone();
        if let Some(env) = f.env.as_mut().filter(|_| commit) {
            ws.commit(
                env,
                &format!("feat: {title} ({fid})\n\nCo-Authored-By: Claude <noreply@anthropic.com>"),
            )?;
        }
        (f.status, f.stage) = ("built".into(), String::new());
        let merge = f.land.as_ref().is_some_and(|x| x.on) && !f.next_round;
        self.s.stood_still = false;
        self.event(&format!(
            "{fid} {title}: built{}. {}",
            if ok { "" } else { ", with open problems" },
            if merge {
                "The review is next."
            } else {
                "Ready for your review."
            }
        ));
        if merge {
            self.begin_land(fid);
        }
        Ok(())
    }

    fn fresh_agents(&mut self, fid: &str) {
        let f = self.fm(fid);
        f.test_spent += f.tester_cost();
        f.spent += f.agents.values().map(|a| a.cost).sum::<f64>();
        f.agents.clear();
        f.pending.clear();
    }

    fn start_round(&mut self, fid: &str) {
        let f = self.fm(fid);
        f.round += 1;
        (f.next_round, f.queued, f.gate, f.status) = (false, true, None, "ready".into());
        f.pending.clear();
        if let Some(land) = f.land.as_mut() {
            land.again();
        }
        f.from = Some(crate::state::From {
            step: "plan".into(),
            at: now(),
        });
        self.try_failed.remove(fid);
        self.adopt(fid);
        self.place(fid, Some(""));
    }
}

/// The test result when no agent tested it.
fn untested(f: &Feature) -> Value {
    if f.mark("test").is_some() {
        json!({})
    } else {
        json!({"incomplete": "you chose to skip testing"})
    }
}

/// A message for Claude's input stream.
fn said(text: &str) -> String {
    json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}}).to_string()
}

/// Do these records of a step belong to one of these names?
fn belongs(key: &str, names: &[String]) -> bool {
    names.iter().any(|n| {
        key == n
            || key
                .strip_prefix(n.as_str())
                .is_some_and(|x| x.starts_with('-'))
    })
}

/// How the records of each step begin.
fn records(step: &str, r: usize) -> Vec<String> {
    match step {
        "brainstorm" => vec!["spec".into()],
        "plan" => vec![format!("plan-{r}")],
        "build" => vec![
            format!("build-{r}"),
            format!("fix-{r}-change"),
            format!("fix-{r}-input"),
        ],
        "checks" => vec![format!("fix-{r}-build"), format!("fix-{r}-end")],
        _ => vec![
            format!("test-{r}"),
            format!("fix-{r}-test"),
            format!("fix-{r}-start"),
        ],
    }
}

/// The user's requirement list as tasks: id, title, tier and line, with the indented lines below it.
fn requirements(text: &str, tiers: &[String]) -> Vec<[String; 4]> {
    let (mut out, mut tier) = (vec![], None);
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("## ") {
            tier = re!(r"^## (.+?)(?: \(\d+\))?$")
                .captures(line)
                .map(|m| m[1].to_string())
                .filter(|t| tiers.contains(t));
        } else if let (Some(t), Some(m)) = (
            &tier,
            re!(r"^- \*\*([A-Z][A-Z0-9]*-\d+) (.+?)\*\*").captures(line),
        ) {
            let mut below = vec![];
            while let Some(x) = lines.next_if(|x| x.starts_with([' ', '\t']) || x.trim().is_empty())
            {
                below.push(x.trim_end());
            }
            let mut whole = vec![line.trim_start_matches("- ")];
            whole.extend(unindented(below));
            out.push([m[1].into(), m[2].into(), t.clone(), whole.join("\n")]);
        }
    }
    out
}

/// The lines below an item without the indentation they share and without blank lines at the end.
fn unindented(mut lines: Vec<&str>) -> Vec<&str> {
    while lines.last().is_some_and(|x| x.is_empty()) {
        lines.pop();
    }
    let shared = lines
        .iter()
        .filter(|x| !x.is_empty())
        .map(|x| {
            x.strip_suffix(x.trim_start_matches([' ', '\t']))
                .unwrap_or_default()
        })
        .reduce(|a, b| {
            // only spaces and tabs, so bytes are characters
            let same = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
            a.get(..same).unwrap_or_default()
        })
        .unwrap_or_default();
    lines
        .iter()
        .map(|x| x.strip_prefix(shared).unwrap_or(x))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Real;

    #[test]
    fn only_a_demo_says_that_it_is_one() {
        let d = tempfile::tempdir().unwrap();
        for (name, marked) in [("real", false), ("demo", true)] {
            let at = d.path().join(name);
            std::fs::create_dir_all(at.join("project/app/.git")).unwrap();
            std::fs::write(
                at.join("project/midas.json"),
                r#"{"base": "trunk", "repos": [{"key": "app"}]}"#,
            )
            .unwrap();
            if marked {
                std::fs::write(at.join(crate::demo::MARK), "").unwrap();
            }
            let mut cfg = crate::demo::settings(&at).unwrap();
            cfg.min_free_disk_gb = 0.0;
            let ctx = Arc::new(Ctx::new(&at, cfg).unwrap());
            let r = Runner::new(ctx.clone(), Real::new(ctx), true).unwrap();
            let about = r.about();
            assert_eq!(about.get("demo").is_some(), marked, "{about}");
        }
    }

    fn listed(text: &str) -> Vec<[String; 4]> {
        requirements(text, &["Must have".into(), "Should have".into()])
    }

    fn item(id: &str, title: &str, tier: &str, line: &str) -> [String; 4] {
        [id, title, tier, line].map(String::from)
    }

    /// The only item of a list with this text below the heading.
    fn line_of(items: &str) -> String {
        let all = listed(&format!("## Must have\n{items}"));
        assert_eq!(all.len(), 1, "{all:?}");
        all[0][3].clone()
    }

    #[test]
    fn items_of_one_line_are_read_as_they_are() {
        let text = "# List\n## Must have (2)\n\n- **SHOP-2 Pay**  by   invoice  \n\n- **SHOP-1 Ship** now\n\n## Later\n- **SHOP-3 No** no\n## Should have\n- **SHOP-4 Export**\n";
        assert_eq!(
            listed(text),
            [
                item(
                    "SHOP-2",
                    "Pay",
                    "Must have",
                    "**SHOP-2 Pay**  by   invoice  "
                ),
                item("SHOP-1", "Ship", "Must have", "**SHOP-1 Ship** now"),
                item("SHOP-4", "Export", "Should have", "**SHOP-4 Export**"),
            ]
        );
    }

    #[test]
    fn indented_lines_below_an_item_belong_to_it() {
        for first in ["**SHOP-12 Pay** Later", "**SHOP-12 Pay**"] {
            let items = format!("- {first}\n  - a  \n  - b\n  - c\n");
            assert_eq!(line_of(&items), format!("{first}\n- a\n- b\n- c"));
        }
    }

    #[test]
    fn levels_and_paragraphs_are_kept() {
        let text =
            "## Must have\n- **SHOP-1 A**\n  - a\n    - below\n   \n  More.\n\n\n- **SHOP-2 B**\n";
        assert_eq!(
            listed(text),
            [
                item(
                    "SHOP-1",
                    "A",
                    "Must have",
                    "**SHOP-1 A**\n- a\n  - below\n\nMore."
                ),
                item("SHOP-2", "B", "Must have", "**SHOP-2 B**"),
            ]
        );
    }

    #[test]
    fn an_unindented_line_ends_an_item() {
        for end in ["A paragraph", "- point", "### heading", "## Should have"] {
            let items = format!("- **SHOP-1 A**\n  kept\n{end}\n  nobody's\n");
            assert_eq!(line_of(&items), "**SHOP-1 A**\nkept", "{end}");
        }
    }

    #[test]
    fn indented_items_and_headings_are_text() {
        let text = "## Must have\n- **SHOP-1 A**\n  - **SHOP-13 Title**\n  ## Should have\n- **SHOP-2 B**\n";
        assert_eq!(
            listed(text),
            [
                item(
                    "SHOP-1",
                    "A",
                    "Must have",
                    "**SHOP-1 A**\n- **SHOP-13 Title**\n## Should have"
                ),
                item("SHOP-2", "B", "Must have", "**SHOP-2 B**"),
            ]
        );
    }

    #[test]
    fn lines_below_an_item_of_an_unknown_tier_are_ignored() {
        let text = "## Later\n- **SHOP-1 A**\n  - a\n## Must have\n- **SHOP-2 B**\n";
        assert_eq!(
            listed(text),
            [item("SHOP-2", "B", "Must have", "**SHOP-2 B**")]
        );
    }

    #[test]
    fn a_number_twice_keeps_its_own_lines() {
        let text = "## Must have\n- **SHOP-1 A**\n  one\n- **SHOP-1 B**\n  two\n";
        assert_eq!(
            listed(text),
            [
                item("SHOP-1", "A", "Must have", "**SHOP-1 A**\none"),
                item("SHOP-1", "B", "Must have", "**SHOP-1 B**\ntwo"),
            ]
        );
    }

    #[test]
    fn tabs_windows_line_ends_and_no_last_line_end_work() {
        for (items, want) in [
            ("- **SHOP-1 A**\n\ta\n\t\tb", "**SHOP-1 A**\na\n\tb"),
            ("- **SHOP-1 A**\n\ta\n  b", "**SHOP-1 A**\n\ta\n  b"),
            (
                "- **SHOP-1 A**\r\n  a\r\n\r\n  b\r\n",
                "**SHOP-1 A**\na\n\nb",
            ),
            ("- **SHOP-1 A**\n  a", "**SHOP-1 A**\na"),
        ] {
            assert_eq!(line_of(items), want, "{items:?}");
        }
    }
}
