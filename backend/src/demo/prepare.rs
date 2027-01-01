//! The first run of the demo: the real loop, with the scripted agents, brings the tasks into their states.
//! It runs as `midas demo-part prepare`, a process of its own, so that the loop's lines go to a log.
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::agent::Now;
use super::parts::sample_log;
use super::project::{API, WEB, make};
use super::{LAYOUT, READY};
use crate::config::{Ctx, Slot, find_home};
use crate::envs::{Failures, Files, Services, StartError};
use crate::process::Res;
use crate::runner::{Core, Runner};
use crate::saving;
use crate::state::{Env, Trail, event_task};
use crate::util::{local, now};
use crate::workspace::{Real, Workspace};

/// The longest that one step of the preparation may take.
const LIMIT: Duration = Duration::from_secs(40);
const DAY: f64 = 86400.0;
/// The tasks that are built, or tried: how long ago each ended, in seconds.
const BUILT: [(&str, f64); 5] = [
    ("LRN-001", 5.0 * DAY),
    ("LRN-002", 3.0 * DAY),
    ("LRN-010", 2.0 * DAY),
    ("LRN-003", DAY),
    ("LRN-005", 3.0 * 3600.0),
];
/// The tasks that stop to wait for the user.
const ASKING: [(&str, f64); 2] = [("LRN-004", 2.0 * 3600.0), ("LRN-011", 3600.0)];
/// The task that stops halfway.
const HALFWAY: (&str, f64) = ("LRN-012", 600.0);
/// Where every task has to be at the end, and whether it is queued.
const EXPECTED: [(&str, &str, bool); 14] = [
    ("LRN-001", "merged", false),
    ("LRN-002", "approved", false),
    ("LRN-003", "built", false),
    ("LRN-004", "waiting", false),
    ("LRN-005", "failed", false),
    ("LRN-010", "approved", false),
    ("LRN-011", "waiting", false),
    ("LRN-012", "building", false),
    ("LRN-013", "ready", true),
    ("LRN-014", "ready", true),
    ("LRN-020", "paused", false),
    ("LRN-021", "ready", false),
    ("LRN-022", "ready", false),
    ("LRN-023", "ready", false),
];

/// Services that are not there: the preparation has nothing to start.
struct NoServices;
impl Services for NoServices {
    fn places(&self) -> Vec<(String, String)> {
        vec![("Page".into(), "http://localhost:1".into())]
    }
    fn front(&self) -> Option<u16> {
        Some(1)
    }
    fn stop(&self) {}
}

/// The real world without what takes long or reaches the user: checks, services and alerts.
struct Quick(Arc<Real>);

impl Workspace for Quick {
    fn new_work_item(&self, slug: &str) -> Res<String> {
        self.0.new_work_item(slug)
    }
    fn create(&self, fid: &str, slug: &str, base: Option<&str>) -> Res<Env> {
        self.0.create(fid, slug, base)
    }
    fn adopt(&self, env: &mut Env) -> Res<()> {
        self.0.adopt(env)
    }
    fn assert_untouched(&self, env: &Env) -> Res<()> {
        self.0.assert_untouched(env)
    }
    fn changed(&self, env: &Env, whole: bool) -> Res<Files> {
        self.0.changed(env, whole)
    }
    fn discard(&self, env: &Env) -> Res<bool> {
        self.0.discard(env)
    }
    fn slim(&self, env: &Env) {
        self.0.slim(env);
    }
    fn lacks(&self, env: &Env) -> bool {
        self.0.lacks(env)
    }
    fn restore(&self, env: &Env) -> Res<()> {
        self.0.restore(env)
    }
    fn commit(&self, env: &mut Env, message: &str) -> Res<()> {
        self.0.commit(env, message)
    }
    fn checks(&self, _: &Env, _: &(dyn Fn() -> bool + Sync)) -> Res<Failures> {
        Ok(Failures::new())
    }
    fn ready(&self, _: &Env) -> Res<()> {
        Ok(())
    }
    fn stack(&self, _: &Env, _: Slot) -> Result<Arc<dyn Services>, StartError> {
        Ok(Arc::new(NoServices))
    }
    fn ai_spend(&self, _: &Env) -> Res<f64> {
        Ok(0.0)
    }
    fn notify(&self, _: &str) {}
}

/// Makes the demo in a folder that has the mark. Ends the process if the one that started it is gone.
///
/// # Errors
/// What did not work, or what took too long.
pub fn run(demo: &Path) -> Result<(), String> {
    std::thread::spawn(|| {
        let (mut input, mut some) = (std::io::stdin().lock(), [0; 64]);
        while matches!(input.read(&mut some), Ok(n) if n > 0) {}
        std::process::exit(1);
    });
    // a second subscriber is not possible, and then there is one already
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .try_init();
    make(demo)?;
    let project = demo.join("project");
    let ctx = Ctx::load(&find_home(), Some(&project.to_string_lossy()))?;
    // whatever waits for the user is set aside at once
    ctx.set(|c| c.reply_minutes = -1.0);
    let ctx = Arc::new(ctx);
    let r = Runner::new(ctx.clone(), Arc::new(Quick(Real::new(ctx.clone()))), false)?;
    // before the loop starts, or a quick triage would let it start a task
    act(&r, &json!({"action": "auto", "on": false}))?;
    let me = r.clone();
    let work = std::thread::spawn(move || me.run());
    let done = states(demo, &r);
    r.shutdown();
    let end = Instant::now() + LIMIT;
    while !work.is_finished() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (mark, halfway) = done?;
    if !work.is_finished() {
        return Err("The demo's loop did not stop.".into());
    }
    {
        let mut c = r.lock();
        c.save();
        date_back(&mut c, halfway, mark, HALFWAY.1);
        c.save();
        c.report();
        compare(&c)?;
    }
    let run = ctx.data.join("run");
    let wrote = |file: std::path::PathBuf, text: &str| {
        std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))
    };
    std::fs::create_dir_all(&run).map_err(|e| format!("{}: {e}", run.display()))?;
    for id in ["api", "web"] {
        wrote(run.join(format!("own-{id}.log")), &sample_log(id))?;
    }
    let now_file = demo.join("agents/now.json");
    std::fs::remove_file(&now_file).map_err(|e| format!("{}: {e}", now_file.display()))?;
    wrote(demo.join(READY), LAYOUT)
}

/// The steps with the loop running. Returns where the events of the halfway task begin, and its id.
fn states(demo: &Path, r: &Arc<Runner>) -> Result<(usize, &'static str), String> {
    until(r, "the order of the queue", |c| {
        c.current.is_none() && c.phase.starts_with("waiting")
    })?;
    // the triage happened before the first task
    {
        let mut c = r.lock();
        let end = now() - BUILT[0].1 - 3600.0;
        events_back(&mut c.s.events, end - 60.0, end);
        own_events(&mut c);
        c.save();
    }
    for (fid, ago) in BUILT {
        let mark = r.lock().s.events.len();
        tell_agents(demo, ago, (fid == "LRN-005").then_some(fid), None)?;
        act(
            r,
            &json!({"action": "stops", "features": [fid], "stops": []}),
        )?;
        start(r, fid)?;
        finish(r, fid, &["built", "failed"])?;
        match fid {
            "LRN-001" => {
                approve(r, fid)?;
                commit(r, fid)?;
                push(r, fid)?;
                act(r, &json!({"action": "merged", "features": [fid]}))?;
            }
            "LRN-002" => {
                approve(r, fid)?;
                commit(r, fid)?;
            }
            "LRN-010" => approve(r, fid)?,
            _ => {}
        }
        date_back(&mut r.lock(), fid, mark, ago);
    }
    for (fid, ago) in ASKING {
        let mark = r.lock().s.events.len();
        tell_agents(demo, ago, None, None)?;
        start(r, fid)?;
        finish(r, fid, &["waiting"])?;
        date_back(&mut r.lock(), fid, mark, ago);
    }
    let (fid, ago) = HALFWAY;
    let mark = r.lock().s.events.len();
    tell_agents(demo, ago, None, Some(fid))?;
    act(
        r,
        &json!({"action": "stops", "features": [fid], "stops": []}),
    )?;
    start(r, fid)?;
    until(r, "a task to stop halfway", |c| {
        let f = c.f(fid);
        f.steps.contains_key("build-0-0-API-1")
            && f.pending.get("build-0-0-WEB-1").is_some_and(|p| p.sent)
    })?;
    // only while that task hangs: earlier, the loop would start these
    act(
        r,
        &json!({"action": "queue", "features": ["LRN-013", "LRN-014"]}),
    )?;
    act(r, &json!({"action": "hold", "features": ["LRN-020"]}))?;
    act(r, &json!({"action": "auto", "on": true}))?;
    Ok((mark, fid))
}

fn tell_agents(
    demo: &Path,
    ago: f64,
    fail: Option<&str>,
    halt: Option<&str>,
) -> Result<(), String> {
    Now {
        fast: true,
        ago_days: ago / DAY,
        fail: fail.map(String::from),
        halt: halt.map(String::from),
    }
    .write(demo)
}

/// An action of the page. One that is refused stops the preparation.
fn act(r: &Arc<Runner>, what: &Value) -> Result<(), String> {
    match r.action(what)? {
        None => Ok(()),
        Some(why) => Err(format!("The demo could not be prepared: {why}")),
    }
}

fn start(r: &Arc<Runner>, fid: &str) -> Result<(), String> {
    act(
        r,
        &json!({"action": "start", "features": [fid], "force": true}),
    )
}

fn approve(r: &Arc<Runner>, fid: &str) -> Result<(), String> {
    act(r, &json!({"action": "approve", "features": [fid]}))
}

/// Commits all that the task changed, with the messages that the page would show.
fn commit(r: &Arc<Runner>, fid: &str) -> Result<(), String> {
    let shown = r.changes(fid);
    let Some(shown) = shown["repos"].as_object() else {
        return Err(format!("{fid} shows no changes to commit: {shown}"));
    };
    let repos: serde_json::Map<String, Value> = shown
        .iter()
        .map(|(repo, x)| {
            let files: Vec<&Value> = x["files"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| &f["file"])
                .collect();
            let one = json!({"files": files, "message": x["message"], "print": x["print"]});
            (repo.clone(), one)
        })
        .collect();
    act(
        r,
        &json!({"action": "commit", "feature": fid, "repos": repos}),
    )
}

fn push(r: &Arc<Runner>, fid: &str) -> Result<(), String> {
    let env = r
        .read(fid, |f| f.env.clone())
        .ok_or_else(|| format!("{fid} has no branch to push."))?;
    let mut shas = serde_json::Map::new();
    for repo in [API, WEB] {
        let sha = saving::head(&env, repo).map_err(|e| e.0)?;
        shas.insert(repo.into(), sha.into());
    }
    act(r, &json!({"action": "push", "feature": fid, "shas": shas}))?;
    until(r, "the push", |c| !c.f(fid).git.busy)?;
    let failed = r.read(fid, |f| f.git.error.clone());
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("The demo's push did not work: {failed:?}"))
    }
}

/// Waits until the loop is done with a task, and it stands as said.
fn finish(r: &Runner, fid: &str, status: &[&str]) -> Result<(), String> {
    until(r, &format!("{fid} to be {}", status.join(" or ")), |c| {
        c.current.is_none() && c.f(fid).is(status)
    })
}

fn until(r: &Runner, what: &str, ok: impl Fn(&Core) -> bool) -> Result<(), String> {
    let end = Instant::now() + LIMIT;
    loop {
        {
            let c = r.lock();
            if ok(&c) {
                return Ok(());
            }
            if let Some(why) = &c.s.paused {
                return Err(format!("Waiting for {what}, the loop paused: {why}"));
            }
            if Instant::now() >= end {
                return Err(format!(
                    "Waited {} seconds for {what}. The loop says: {}",
                    LIMIT.as_secs(),
                    c.phase
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// How long a step really takes, in seconds.
fn took(step: &str) -> f64 {
    match step {
        "setup" => 70.0,
        "brainstorm" => 260.0,
        "plan" => 200.0,
        "baseline" => 240.0,
        "build" => 900.0,
        "checks" => 210.0,
        "test" => 420.0,
        _ => 60.0,
    }
}

/// Gives the steps lengths as they would have, the last one ending at `end`. Returns when the first began.
fn trail_back(trail: &mut [Trail], varied: usize, end: f64) -> f64 {
    let mut at = end;
    for (n, x) in trail.iter_mut().enumerate().rev() {
        let part = u8::try_from((varied + n) % 5).unwrap_or_default();
        x.end = Some(at);
        at -= took(&x.step) * (0.75 + f64::from(part) / 8.0);
        (x.at, x.held, x.held_to) = (at, None, None);
    }
    at
}

/// Spreads the times in front of these events from `start` to `end`, in their order.
fn events_back(events: &mut [String], start: f64, end: f64) {
    let step = (end - start) / f64::from(u32::try_from(events.len()).unwrap_or(u32::MAX).max(1));
    let mut at = start;
    for line in events {
        at += step;
        if let Some((_, text)) = line.split_once("  ") {
            // the preparation sets questions aside at once, which is no time to tell of
            let text = text.replace(", -1 minutes to reply", "");
            *line = format!("{}  {text}", local(at).format("%Y-%m-%d %H:%M"));
        }
    }
}

/// Dates what happened to a task back, so that it ended `ago` seconds before now.
fn date_back(c: &mut Core, fid: &str, mark: usize, ago: f64) {
    let end = now() - ago;
    let Some(f) = c.s.features.get_mut(fid) else {
        return;
    };
    let varied = f.title.chars().count();
    let start = trail_back(&mut f.trail, varied, end);
    f.since = Some(end);
    if f.git.at.is_some() {
        f.git.at = Some(end);
    }
    let mark = mark.min(c.s.events.len());
    if let Some(new) = c.s.events.get_mut(mark..) {
        events_back(new, start, end);
    }
    own_events(c);
}

/// Each task keeps its own part of the events, so the new times go there too.
fn own_events(c: &mut Core) {
    let all = &c.s.events;
    for (id, f) in &mut c.s.features {
        let own = |line: &&String| {
            line.split_once("  ")
                .is_some_and(|(_, text)| event_task(text) == id)
        };
        f.events = all.iter().filter(own).cloned().collect();
    }
}

/// Err if a task is not where the demo wants it.
fn compare(c: &Core) -> Result<(), String> {
    for (fid, status, queued) in EXPECTED {
        let found = c.s.features.get(fid);
        // a task that waits for the user stays queued as it was started
        if !found.is_some_and(|f| f.status == status && (status != "ready" || f.queued == queued)) {
            return Err(format!(
                "The demo could not be prepared: {fid} should be {status}, and is {}.",
                found.map_or("missing", |f| f.status.as_str())
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::project::TASKS;
    use crate::util::parse_clock;

    fn step(step: &str) -> Trail {
        Trail {
            step: step.into(),
            text: String::new(),
            at: now(),
            end: None,
            held: Some(1.0),
            held_to: None,
            bad: None,
        }
    }

    #[test]
    fn steps_and_events_set_back_keep_their_order_and_end_in_the_past() {
        let end = now() - 600.0;
        let mut trail = ["setup", "brainstorm", "plan", "build", "test"].map(step);
        let mut events: Vec<String> = ["one", "two", "three"]
            .map(|x| format!("2000-01-01 10:00  {x}"))
            .into();

        let start = trail_back(&mut trail, 7, end);
        events_back(&mut events, start, end);

        let times: Vec<(f64, f64)> = trail
            .iter()
            .map(|x| (x.at, x.end.unwrap_or_default()))
            .collect();
        assert!(times.iter().all(|x| x.0 < x.1 && x.1 < now()), "{times:?}");
        assert!(times.windows(2).all(|w| w[0].1 <= w[1].0), "{times:?}");
        let written: Vec<f64> = events
            .iter()
            .filter_map(|x| parse_clock(x.split_once("  ")?.0))
            .collect();
        assert_eq!(written.len(), 3, "{events:?}");
        assert!(written.is_sorted() && written[2] < now(), "{events:?}");
        assert!(events[2].ends_with("  three"), "{events:?}");
    }

    #[test]
    fn every_task_has_an_expected_state() {
        let expected: Vec<&str> = EXPECTED.iter().map(|x| x.0).collect();
        let all: Vec<&str> = TASKS.iter().map(|x| x.id).collect();
        assert_eq!(expected, all);
    }
}
