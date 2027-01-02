//! The whole loop with a scripted stand-in for Claude and a scripted outside world. No AI cost, no network, no desktop alerts.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{JoinHandle, sleep, spawn};
use std::time::Duration;

use serde_json::{Value, json};

use common::{Scripted, act, ctx, kinds, says, until};
use midas::config::Ctx;
use midas::envs::StartError;
use midas::process::EnvError;
use midas::runner::{Core, IDLE, Runner};
use midas::state::{Feature, Gate, Question, Trail};
use midas::util::now;
use midas::workspace::Workspace;

const F: &str = "MV2-002";

struct World {
    d: PathBuf,
    ctx: Arc<Ctx>,
    ws: Arc<Scripted>,
    r: Arc<Runner>,
    t: Option<JoinHandle<()>>,
    watcher: Option<JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl Drop for World {
    fn drop(&mut self) {
        self.end();
    }
}

fn ms(n: u64) {
    sleep(Duration::from_millis(n));
}

impl World {
    fn new() -> World {
        World::with(|_| {})
    }
    /// With other settings than usual, changed before the program starts.
    fn with(change: impl FnOnce(&mut Ctx)) -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let mut ctx = ctx(&d);
        change(&mut ctx);
        let (ctx, ws) = (Arc::new(ctx), Scripted::new(&d));
        let r = Runner::new(ctx.clone(), ws.clone(), false).unwrap();
        World {
            d,
            ctx,
            ws,
            r,
            t: None,
            watcher: None,
            _dir: dir,
        }
    }
    /// Start the program again on what the last one left.
    fn again(&mut self, idle: bool) {
        self.end();
        self.r = Runner::new(self.ctx.clone(), self.ws.clone(), idle).unwrap();
    }
    /// A second look at the saved state, beside the program that runs.
    fn peek(&self) -> Feature {
        Runner::new(self.ctx.clone(), self.ws.clone(), true)
            .unwrap()
            .lock()
            .f(F)
            .clone()
    }
    fn end(&mut self) {
        self.r.shutdown();
        for t in [self.t.take(), self.watcher.take()].into_iter().flatten() {
            t.join().unwrap();
        }
    }
    /// The thread that tries a failed save again.
    fn watch(&mut self) {
        let r = self.r.clone();
        self.watcher = Some(spawn(move || r.watch()));
    }
    fn run(&mut self) {
        let r = self.r.clone();
        self.t.get_or_insert_with(|| spawn(move || r.run()));
    }
    #[track_caller]
    fn go(&mut self, what: &str, ok: impl Fn(&World) -> bool) {
        self.run();
        until(&self.r, what, 40, || ok(self));
    }
    #[track_caller]
    fn to(&mut self, fid: &str, status: &str) {
        self.go(&format!("{fid} {status}"), |w| w.st(fid) == status);
    }
    /// Until the loop has left the task as well.
    #[track_caller]
    fn done(&mut self, status: &str) {
        self.go(&format!("{status} and left"), |w| {
            w.st(F) == status && w.r.lock().current.is_none()
        });
    }
    fn st(&self, fid: &str) -> String {
        self.r
            .lock()
            .s
            .features
            .get(fid)
            .map_or(String::new(), |f| f.status.clone())
    }
    fn f(&self) -> Feature {
        self.r.lock().f(F).clone()
    }
    fn edit(&self, f: impl FnOnce(&mut Feature)) {
        f(self.r.lock().fm(F));
    }
    fn flag(&self, name: &str) {
        fs::write(self.d.join(name), "").unwrap();
    }
    fn only(&self, n: usize) {
        self.ctx.set(|c| c.max_features_per_run = Some(n));
    }
    fn calls(&self) -> Vec<Value> {
        lines(&self.d.join("calls.log"))
    }
    /// What each call to one agent said.
    fn told(&self, agent: &str) -> Vec<String> {
        self.calls()
            .iter()
            .filter(|x| x["name"] == agent)
            .map(|x| x["msg"].as_str().unwrap().into())
            .collect()
    }
    fn names(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter(|x| x["f"].as_str().unwrap().contains("mv2-002"))
            .map(|x| x["name"].as_str().unwrap().into())
            .collect()
    }
    fn count(&self, agent: &str) -> usize {
        self.names().iter().filter(|x| *x == agent).count()
    }
    fn act(&self, kind: &str, more: Value) -> Option<String> {
        self.on(kind, F, more)
    }
    fn on(&self, kind: &str, fid: &str, more: Value) -> Option<String> {
        act(
            &self.r,
            midas::util::merged(json!({"action": kind, "feature": fid}), more),
        )
    }
    #[track_caller]
    fn ok(&self, kind: &str, more: Value) {
        assert_eq!(self.act(kind, more), None);
    }
    fn heard_from(&self, fid: &str, agent: &str) -> bool {
        self.r
            .lock()
            .logs
            .get(&(fid.into(), agent.into()))
            .is_some_and(|x| !x.is_empty())
    }
    fn gated(&self) -> bool {
        self.r
            .lock()
            .s
            .features
            .get(F)
            .is_some_and(|f| f.waiting().is_some())
    }
    fn phase(&self, part: &str) -> bool {
        self.r.lock().phase.contains(part)
    }
    fn report(&self) -> String {
        fs::read_to_string(self.ctx.report()).unwrap_or_default()
    }
    /// The queue is ordered and nothing runs by itself.
    fn quiet(&mut self) {
        self.r.lock().s.auto = false;
        self.go("the empty queue", |w| w.phase("queue is empty"));
    }
    /// The tasks are read in, and the loop is not running.
    fn planned() -> World {
        let mut w = World::new();
        w.quiet();
        w.again(true);
        w
    }
    /// MV2-002, put on hold while this agent works.
    fn held(&mut self, agent: &str) {
        self.quiet();
        self.flag(&format!("hang-{agent}"));
        self.ok("start", json!({}));
        let a = agent.to_string();
        self.go("the agent", move |w| {
            w.r.lock().live.keys().any(|k| k.1 == a) && !w.d.join(format!("hang-{a}")).exists()
        });
        says(self.act("mark", json!({"step": "build"})), "Pause");
        self.ok("hold", json!({}));
        self.done("paused");
    }
    fn question(&mut self) -> String {
        self.go("a question", |w| {
            w.r.lock().s.questions.iter().any(|q| q.state == "open")
        });
        self.r.lock().s.questions[0].id.clone()
    }
    /// As if `secs` went by with the computer awake.
    fn later(&self, secs: f64) {
        pass(&mut self.r.lock(), secs);
    }
    /// As if the computer slept for `secs`. The next look at the state notices it.
    fn asleep(&self, secs: f64) {
        let mut c = self.r.lock();
        pass(&mut c, secs);
        c.clocks.wall -= secs;
    }
    /// How long the first question still has, in seconds.
    fn left(&self) -> f64 {
        self.r.lock().s.questions[0].deadline - now()
    }
    /// How long the summary has waited, in seconds.
    fn waited(&self) -> f64 {
        now() - self.f().gate.unwrap().since
    }
    /// Why an agent's last turn went wrong.
    fn error(&self, agent: &str) -> Option<String> {
        self.f().agents[agent].error.clone()
    }
    fn step(&self, id: &str) -> Value {
        self.r.task(F)["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap()
            .clone()
    }
    fn needs(&self) -> Vec<(String, bool)> {
        kinds(&self.r.view()["needs"])
    }
    fn can_mark(&self) -> Vec<(&'static str, Vec<&'static str>)> {
        self.r.lock().markable(F).1.into_iter().collect()
    }
    fn marked(&self) -> Vec<String> {
        self.f().marked.keys().cloned().collect()
    }
}

/// Everything a limit is measured from gets `secs` older.
fn pass(c: &mut Core, secs: f64) {
    for q in c.s.questions.iter_mut().filter(|q| q.state == "open") {
        q.deadline -= secs;
    }
    let gates = c.s.features.values_mut().filter_map(|f| f.gate.as_mut());
    for g in gates.filter(|g| g.answer.is_none()) {
        g.since -= secs;
    }
    for at in c.heard.values_mut() {
        *at -= secs;
    }
}

fn lines(file: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(|x| serde_json::from_str(x).unwrap())
        .collect()
}
fn sorted(mut x: Vec<String>) -> Vec<String> {
    x.sort();
    x
}
fn result(f: &Feature) -> &Value {
    f.result.as_ref().unwrap()
}

#[test]
fn order_models_and_dependencies() {
    let mut w = World::new();
    w.ctx.set(|c| c.tiers = vec!["Must have".into()]);
    w.to("MV2-003", "built");
    assert_eq!(
        (w.st("MV2-001"), w.st("MV2-072")),
        ("ready".into(), "in_progress".into())
    ); // the first waits for MV2-002 to be merged
    assert_eq!(w.names()[..2], ["brainstorm", "planner"]);
    for x in w.calls() {
        assert_eq!(
            x["model"].as_str().unwrap().contains("opus"),
            ["triage", "brainstorm", "planner"].contains(&x["name"].as_str().unwrap()),
            "{x}"
        );
    }
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    w.to("MV2-001", "built");
}

#[test]
fn documents_of_every_task_are_listed_for_the_search() {
    let w = World::new();
    let add = |id: &str, file: Option<&str>| {
        let mut f = Feature::new(id, "T", "Must have", "", &[]);
        if let Some(file) = file {
            let dir = w.d.join(format!("docs-{id}"));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(file), "x".repeat(61)).unwrap();
            f.work = Some(dir.to_string_lossy().into());
        }
        let mut c = w.r.lock();
        c.s.order.push(id.into());
        c.s.features.insert(id.into(), f);
    };
    add("MV2-001", Some("brief.md"));
    add("MV2-002", Some("plan.md"));
    add("MV2-003", Some("brief.md"));
    add("MV2-010", None);
    w.r.lock().fm("MV2-003").status = "deleted".into();
    let all = w.r.docs();
    let of = |id: &str| {
        all.as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .map(|x| x["docs"].clone())
    };
    assert_eq!(
        of("MV2-001"),
        Some(json!([{"file": "brief.md", "name": "Brief"}]))
    );
    assert_eq!(
        of("MV2-002"),
        Some(json!([{"file": "plan.md", "name": "Plan"}]))
    );
    assert_eq!(of("MV2-003"), None, "a deleted task is left out");
    assert_eq!(of("MV2-010"), Some(json!([])), "no folder, no documents");
    for id in ["MV2-001", "MV2-002", "MV2-010"] {
        assert_eq!(
            of(id),
            Some(w.r.task(id)["docs"].clone()),
            "the task's page lists the same"
        );
    }
}

#[test]
fn explain_is_read_only_and_leaves_the_agent_alone() {
    let mut w = World::new();
    w.only(1);
    w.done("built");
    let same = |f: &Feature| json!([f.agents, f.steps, f.round, f.status]);
    let before = w.f();
    let done = |w: &mut World, n: usize| {
        w.go("the answer", |w| {
            w.f().asks.len() == n && w.r.lock().asking.is_empty()
        });
    };
    w.ok("explain", json!({"text": "Why {this}?"}));
    says(
        w.act("explain", json!({"text": "And that?"})),
        "still being answered",
    );
    done(&mut w, 1);
    w.ok(
        "explain",
        json!({"text": "And slower?", "agent": "planner"}),
    );
    done(&mut w, 2);
    w.ok("explain", json!({"text": "Follow-up", "agent": "planner"}));
    done(&mut w, 3);
    says(
        w.act("explain", json!({"text": "x", "agent": "nobody"})),
        "no longer",
    );
    says(w.act("explain", json!({"text": " "})), "Type");
    let a = lines(&w.d.join("asks.log"));
    let args = |i: usize| a[i]["args"].to_string();
    for i in 0..3 {
        assert!(args(i).contains(r#""--tools","Read,Grep,Glob""#));
    }
    assert!(
        a[0]["msg"].as_str().unwrap().contains("Why {this}?")
            && !args(0).contains("--resume")
            && args(0).contains("sonnet")
    );
    assert!(
        args(1).contains("--fork-session")
            && args(1).contains(before.agents["planner"].session.as_ref().unwrap())
            && args(1).contains("opus")
    );
    assert!(!args(2).contains("--fork-session") && args(2).contains("--resume"));
    let f = w.f();
    assert_eq!(same(&before), same(&f));
    assert!(f.spent > before.spent);
    assert!(w.needs().contains(&("answer".into(), false)));
    w.ok("seen", json!({}));
    assert!(!w.needs().iter().any(|x| x.0 == "answer"));
}

#[test]
fn agents_may_not_read_any_env_file() {
    let secret = [
        "Mimir/.env",
        "Mimir/.env.local",
        "Mimir/.env.production",
        "Mimir/apps/web/.env",
        "Mimir/apps/web/.env.local",
        "Mimir/app/[id]/.env.local",
        "other/.env.local",
    ];
    let open = [
        "Mimir/.env.example",
        "Mimir/apps/web/.env.example",
        "Mimir/.envrc",
        "Mimir/a.txt",
        "Mimir/data/features/X/mimir-frontend/.env",
    ];
    let mut w = World::with(|ctx| {
        // the backend beside the project folder, Midas's own folders inside it
        let project = Arc::get_mut(&mut ctx.project).unwrap();
        let repo = |r: &&mut midas::project::Repo| r.key == "mimir-backend";
        project.repos.iter_mut().find(repo).unwrap().path = "../other".into();
        ctx.data = ctx.root.join("data");
        ctx.features = ctx.data.join("features");
        fs::create_dir_all(&ctx.features).unwrap();
        let d = ctx.root.parent().unwrap();
        for x in secret.iter().chain(&open) {
            let at = d.join(x);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, "").unwrap();
        }
    });
    w.only(1);
    w.done("built");
    w.ok("explain", json!({"text": "Why?"}));
    w.go("the answer", |w| {
        w.f().asks.len() == 1 && w.r.lock().asking.is_empty()
    });

    let calls = w.calls();
    let building = |name: &str| {
        let call = calls.iter().find(|x| x["name"] == name).unwrap();
        call["settings"].as_str().unwrap().to_string()
    };
    let asked = lines(&w.d.join("asks.log"));
    let args = asked[0]["args"].as_array().unwrap();
    let at = args.iter().position(|x| x == "--settings").unwrap();
    let all = [
        building("planner"),
        building("BE-1"),
        args[at + 1].as_str().unwrap().to_string(),
    ];

    let rule = |x: &str| format!("Read(/{})", midas::os::rule_path(&w.d.join(x)));
    for settings in all {
        let settings: Value = serde_json::from_str(&settings).unwrap();
        let list = |of: &str| -> Vec<&str> {
            let all = settings["permissions"][of].as_array().unwrap();
            all.iter().map(|x| x.as_str().unwrap()).collect()
        };
        let never = list("deny");
        // and the top .env of each repo, which is not there
        for x in secret
            .iter()
            .chain(&["other/.env", "Mimir/mimir-frontend/.env"])
        {
            assert!(never.contains(&rule(x).as_str()), "{x} in {never:?}");
        }
        assert!(rule("Mimir/app/[id]/.env.local").contains(r"\[id\]"));
        for x in open {
            assert!(!never.contains(&rule(x).as_str()), "{x} in {never:?}");
        }
        assert!(!never.iter().any(|x| x.contains("..")), "{never:?}");
        let once: std::collections::HashSet<_> = never.iter().collect();
        assert_eq!(once.len(), never.len(), "{never:?}");
        let project = format!("Read(/{}/**)", midas::os::rule_path(&w.ctx.root));
        assert!(list("allow").contains(&project.as_str()));
    }
}

#[test]
fn question_can_be_cancelled_and_survives_a_restart() {
    let mut w = World::new();
    w.only(1);
    w.done("built");
    w.ok("explain", json!({"text": "slow one"}));
    w.go("the reader", |w| {
        w.r.lock().asking.get(F).is_some_and(Option::is_some)
    });
    assert_eq!(w.peek().asks[0].state, "failed");
    w.ok("unask", json!({}));
    w.go("the end of it", |w| w.r.lock().asking.is_empty());
    let a = w.f().asks[0].clone();
    assert_eq!(
        (a.state.as_str(), a.error.as_str()),
        ("failed", "You cancelled this question.")
    );
}

#[test]
fn reply_reaches_agent() {
    let mut w = World::new();
    w.only(1);
    w.flag("ask-brainstorm");
    let id = w.question();
    w.ok("answer", json!({"id": id, "text": "B"}));
    w.to(F, "built");
    assert!(w.told("brainstorm")[1].contains("The user says: B"));
}

#[test]
fn timeout_uses_recommendation_and_reports_it() {
    let mut w = World::new();
    w.only(1);
    w.ctx.set(|c| c.reply_minutes = 0.01);
    w.flag("ask-brainstorm");
    w.go("the report", |w| w.report().contains("Went with: A"));
}

#[test]
fn timeout_skip_parks_then_answer_brings_it_back() {
    let mut w = World::new();
    w.ctx.set(|c| c.reply_minutes = 0.01);
    fs::write(w.d.join("ask-brainstorm"), "skip").unwrap();
    w.go("the other task", |w| {
        w.st(F) == "waiting" && w.st("MV2-003") == "built"
    });
    let id = w.r.lock().s.questions[0].id.clone();
    w.ok("answer", json!({"id": id, "text": "B"}));
    w.to(F, "built");
}

#[test]
fn builder_question_goes_to_planner() {
    let mut w = World::new();
    w.only(1);
    w.flag("ask-BE-1");
    w.to(F, "built");
    assert!(w.r.lock().s.questions.is_empty());
    assert!(w.told("BE-1")[1].contains("use B"));
}

#[test]
fn limit_crash_and_missing_file_recover() {
    let mut w = World::new();
    w.only(1);
    w.flag("limit-brainstorm");
    w.flag("nofile-planner");
    w.to(F, "built");
}

/// The reasons that one agent's log gives for runs that ended without a good result.
fn ended(w: &World, agent: &str) -> Vec<String> {
    let log = w.f().work().join(format!("logs/{agent}.jsonl"));
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter_map(|x| serde_json::from_str::<Value>(x).ok()) // the log has empty lines
        .filter(|x| x["type"] == "autobuild")
        .filter_map(|x| x["ended"].as_str().map(String::from))
        .collect()
}

#[test]
fn a_usage_limit_and_a_budget_are_written_in_the_log() {
    let mut w = World::new();
    w.only(1);
    w.flag("limit-brainstorm");
    w.flag("budget-tester");
    w.go("the report", |w| w.report().contains("NOT FINISHED"));
    assert_eq!(ended(&w, "brainstorm"), ["limit"]);
    assert_eq!(ended(&w, "tester"), ["budget"]);
    assert!(
        ended(&w, "planner").is_empty(),
        "a run that went well has none"
    );
}

#[test]
fn pausing_a_task_is_written_in_the_log() {
    let mut w = World::new();
    w.held("planner");
    assert_eq!(ended(&w, "planner"), ["paused"]);
}

#[test]
fn stopping_is_written_in_the_log() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-planner");
    w.go("the planner", |w| w.heard_from(F, "planner"));
    w.end();
    assert_eq!(ended(&w, "planner"), ["stopped"]);
}

#[test]
fn agents_start_without_memory_and_with_the_rest_as_before() {
    let mut w = World::new();
    w.only(1);
    w.to(F, "built");
    let calls = w.calls();
    let first = calls.iter().find(|x| x["name"] == "planner").unwrap();
    let settings: Value = serde_json::from_str(first["settings"].as_str().unwrap()).unwrap();
    assert_eq!(settings["autoMemoryEnabled"], false);
    let denied = settings["permissions"]["deny"].to_string();
    assert!(denied.contains(".env"), "{denied}");
    let hook = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"].to_string();
    assert!(hook.contains("guard"), "{hook}");
    assert_eq!(first["mode"], "auto");
    assert_eq!(
        first["budget"],
        format!("{:.2}", w.ctx.cfg().agent_budget_usd)
    );

    let rules =
        w.r.fill(
            "rules",
            F,
            &[("out", "x.json".into()), ("fields", String::new())],
        )
        .unwrap();
    for part in ["git show <ref>:<file>", "Write tool", "Save no memories"] {
        assert!(rules.contains(part), "{part}");
    }
}

#[test]
fn failed_checks_and_failed_cases_go_back_to_builder() {
    let mut w = World::new();
    w.only(1);
    w.ws.fail("backend: ruff", "a:1:1: x");
    w.flag("fail-tester");
    w.to(F, "built");
    let told = w.told("BE-1");
    assert!(told.iter().any(|x| x.contains("a:1:1")) && told.iter().any(|x| x.contains("boom")));
}

#[test]
fn budget_stop_ends_testing_only() {
    let mut w = World::new();
    w.only(1);
    w.flag("budget-tester");
    w.go("the report", |w| w.report().contains("NOT FINISHED"));
}

#[test]
fn a_missing_program_is_not_sent_to_a_builder() {
    let mut w = World::new();
    w.quiet();
    w.flag("not-installed");
    w.ok("start", json!({}));
    w.done("failed");
    assert!(w.f().note.contains("redis-cli"));
    assert_eq!((w.count("BE-1"), w.count("tester")), (1, 0));
}

fn taken() -> StartError {
    StartError::Taken(vec![("Web".into(), 3100)])
}

/// The task's recorded steps whose names begin like this.
fn steps(w: &World, start: &str) -> Vec<String> {
    let f = w.f();
    f.steps
        .keys()
        .filter(|k| k.starts_with(start))
        .cloned()
        .collect()
}

fn incomplete(w: &World) -> String {
    result(&w.f())["test"]["incomplete"]
        .as_str()
        .unwrap_or_default()
        .into()
}

#[test]
fn a_taken_port_is_not_sent_to_a_builder_and_the_test_can_be_done_again() {
    let mut w = World::new();
    w.quiet();
    *w.ws.starts.lock().unwrap() = vec![Some(taken())];
    w.ok("start", json!({}));
    w.done("built");
    assert!(steps(&w, "fix-").is_empty() && steps(&w, "test-").is_empty());
    assert_eq!((w.count("BE-1"), w.count("tester")), (1, 0));
    assert!(
        incomplete(&w).contains("port 3100 (Web)"),
        "{}",
        incomplete(&w)
    );
    assert!(w.report().contains("3100"), "{}", w.report());
    says(w.act("land", json!({"on": true})), "port 3100 (Web)");
    assert_eq!(w.step("test")["state"], "done");
    w.ok("redo", json!({"step": "test"}));
    w.go("the test again", |w| {
        w.count("tester") == 1 && w.st(F) == "built" && w.r.lock().current.is_none()
    });
    assert_eq!(incomplete(&w), "");
}

#[test]
fn services_that_fail_still_go_to_the_builder() {
    let mut w = World::new();
    w.quiet();
    let failed = Some(StartError::Failed(EnvError("the api crashed".into())));
    *w.ws.starts.lock().unwrap() = vec![failed; 3];
    w.ok("start", json!({}));
    w.done("built");
    assert_eq!(steps(&w, "fix-0-start-").len(), 2);
    assert_eq!(incomplete(&w), "the api crashed");
}

#[test]
fn a_port_taken_after_a_fix_leaves_the_fix_untested_but_checked() {
    let mut w = World::new();
    w.quiet();
    w.flag("fail-tester");
    *w.ws.starts.lock().unwrap() = vec![None, Some(taken())];
    let checks = Arc::new(AtomicUsize::new(0));
    let counted = checks.clone();
    *w.ws.before_checks.lock().unwrap() = Some(Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    w.ok("start", json!({}));
    w.done("built");
    assert_eq!(steps(&w, "fix-").len(), 1);
    assert_eq!(steps(&w, "fix-0-test-0-").len(), 1);
    assert!(
        incomplete(&w).contains("latest fixes were not tested"),
        "{}",
        incomplete(&w)
    );
    assert_eq!(checks.load(Ordering::SeqCst), 2); // after the build, and after the fix
}

#[test]
fn message_to_running_agent() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-FE-1");
    w.go("the builder", |w| w.heard_from(F, "FE-1"));
    w.ok("message", json!({"agent": "FE-1", "text": "hello"}));
    w.to(F, "built");
    assert!(
        fs::read_to_string(w.d.join("heard"))
            .unwrap()
            .contains("hello")
    );
}

#[test]
fn skip_while_running() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-planner");
    w.go("the planner", |w| w.heard_from(F, "planner"));
    w.ok("skip", json!({}));
    w.go("the next task", |w| {
        w.st(F) == "skipped" && w.st("MV2-003") == "built"
    });
    assert_eq!(ended(&w, "planner"), ["dropped"]);
}

#[test]
fn restart_continues_same_session() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-planner");
    w.go("the planner", |w| w.heard_from(F, "planner"));
    w.again(false);
    w.to(F, "built");
    let p: Vec<Value> = w
        .calls()
        .into_iter()
        .filter(|x| x["name"] == "planner")
        .collect();
    assert_eq!((&p[1]["resume"], w.count("brainstorm")), (&json!(true), 1));
}

#[test]
fn undelivered_answer_survives_restart() {
    let mut w = World::new();
    w.only(1);
    w.flag("ask-brainstorm");
    let id = w.question();
    w.r.lock().s.limit.until = Some(now() + 3600.0); // the answer is given, but cannot be sent yet
    w.ok("answer", json!({"id": id, "text": "B"}));
    ms(500);
    w.end();
    assert_eq!(w.count("brainstorm"), 1);
    w.again(false);
    w.r.lock().s.limit.until = Some(0.0);
    w.to(F, "built");
    assert!(w.told("brainstorm")[1].contains("The user says: B"));
}

#[test]
fn queued_message_survives_restart() {
    let mut w = World::new();
    w.only(1);
    w.ws.fail("backend: ruff", "a:1:1: x");
    let r = Arc::downgrade(&w.r);
    // the usage limit is reached during the checks, so the fix cannot be sent
    *w.ws.before_checks.lock().unwrap() = Some(Box::new(move || {
        if let Some(r) = r.upgrade() {
            r.lock().s.limit.until = Some(now() + 3600.0);
        }
    }));
    w.go("the checks", |w| w.phase("running lint"));
    w.end();
    *w.ws.before_checks.lock().unwrap() = None;
    w.ws.bad.lock().unwrap().clear();
    w.ws.fail("backend: ruff", "a:1:1: x");
    w.again(false);
    w.r.lock().s.limit.until = Some(0.0);
    w.to(F, "built");
    assert!(w.told("BE-1").iter().any(|x| x.contains("a:1:1")));
}

/// A task whose checks found something, held at the usage limit before the fix can be sent.
fn held_in_the_checks() -> World {
    let mut w = World::new();
    w.only(1);
    w.ws.fail("backend: ruff", "a:1:1: x");
    let r = Arc::downgrade(&w.r);
    *w.ws.before_checks.lock().unwrap() = Some(Box::new(move || {
        if let Some(r) = r.upgrade() {
            r.lock().s.limit.until = Some(now() + 3600.0);
        }
    }));
    w.go("the hold", |w| {
        let c = w.r.lock();
        let f = c.s.features.get(F);
        f.is_some_and(|f| f.trail.iter().any(|t| t.held.is_some()))
    });
    *w.ws.before_checks.lock().unwrap() = None;
    w
}

fn checks_ms(w: &World) -> i64 {
    w.step("checks")["ms"].as_i64().unwrap()
}

#[test]
fn a_step_stands_still_at_the_usage_limit() {
    let mut w = held_in_the_checks();
    let before = checks_ms(&w);
    ms(2500);
    let after = checks_ms(&w);
    assert!(after - before < 1500, "{before} became {after}");
    w.r.lock().s.limit.until = Some(0.0);
    w.to(F, "built");
    let held: f64 = w.f().trail.iter().filter_map(|t| t.held).sum();
    assert!(held >= 2.0, "held {held}");
}

#[test]
fn time_held_up_stays_taken_off_when_the_task_is_stopped_during_it() {
    let mut w = held_in_the_checks();
    ms(2500);
    w.ok("hold", json!({}));
    w.done("paused");
    let stopped = checks_ms(&w);
    assert!(stopped < 1500, "{stopped}");
    ms(1200);
    assert_eq!(checks_ms(&w), stopped);
}

/// A finished task that took these times.
fn finished(id: &str, stages: &[(&str, f64)]) -> Feature {
    let mut f = Feature::new(id, "t", "", "", &[]);
    f.status = "built".into();
    let mut at = 1000.0;
    for (step, secs) in stages {
        f.trail.push(Trail {
            step: (*step).into(),
            text: (*step).into(),
            at,
            end: Some(at + secs),
            held: None,
            held_to: None,
            bad: None,
        });
        at += secs;
    }
    f
}

#[test]
fn the_page_gets_the_usual_times_and_what_is_left() {
    let mut w = World::new();
    w.flag("hang-planner");
    w.quiet();
    w.ok("start", json!({}));
    w.go("the planner", |w| w.heard_from(F, "planner"));
    let add = |f: Feature| w.r.lock().s.features.insert(f.id.clone(), f);
    add(finished("OLD-1", &[("plan", 540.0), ("build", 100.0)]));
    let eta = || (w.r.task(F)["eta"].clone(), w.r.view()["eta"].clone());
    assert_eq!(
        (w.r.task(F)["usual"].clone(), eta()),
        (Value::Null, (Value::Null, Value::Null)),
        "one finished task"
    );
    add(finished("OLD-2", &[("plan", 60.0), ("build", 100.0)]));
    assert_eq!(
        w.r.task(F)["usual"],
        json!({"plan": 300_000, "build": 100_000})
    );
    let (task, view) = eta();
    let (task, view) = (task.as_i64().unwrap(), view.as_i64().unwrap());
    assert!((task - view).abs() <= 1 && task > 300, "{task} {view}");
    w.r.lock().s.paused = Some("you pressed Pause".into());
    assert_eq!(eta(), (Value::Null, Value::Null), "paused");
}

#[test]
fn testing_budget_covers_change_rounds() {
    let mut w = World::new();
    w.to(F, "built");
    w.edit(|f| f.agents["tester"].cost = 1.3);
    w.ok("revise", json!({"text": "x"}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    assert!(
        result(&w.f())["test"]["incomplete"]
            .as_str()
            .unwrap()
            .contains("already used")
    );
}

#[test]
fn change_request_runs_another_round() {
    let mut w = World::new();
    w.to(F, "built");
    w.ok("revise", json!({"text": "make it blue"}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    assert_eq!(w.count("tester-r1"), 1);
}

#[test]
fn page_shows_agent_states() {
    let mut w = World::new();
    w.only(1);
    w.flag("ask-BE-1");
    w.flag("hang-FE-1");
    let seen = Arc::new(Mutex::new(HashSet::new()));
    // Between the builders and the tester the agents pass in moments, too fast to catch by looking now and then.
    let (r, at_checks) = (Arc::downgrade(&w.r), seen.clone());
    *w.ws.before_checks.lock().unwrap() = Some(Box::new(move || {
        if let Some(r) = r.upgrade() {
            at_checks.lock().unwrap().extend(agent_states(&r));
        }
    }));
    w.go("the end", |w| {
        let mut seen = seen.lock().unwrap();
        seen.extend(agent_states(&w.r));
        // FE-1 is held until both are seen: the other agents are too quick to be sure of.
        if ["FE-1 working", "planner standby"]
            .iter()
            .all(|x| seen.contains(*x))
        {
            w.r.lock().send(&(F.into(), "FE-1".into()), "go on");
        }
        w.st(F) == "built"
    });
    let seen = seen.lock().unwrap();
    for x in [
        "brainstorm finished",
        "FE-1 working",
        "planner standby",
        "tester upcoming",
    ] {
        assert!(seen.contains(x), "{x}: {seen:?}");
    }
}

/// Every agent on the page with its state, such as "FE-1 working".
fn agent_states(r: &Runner) -> Vec<String> {
    r.view()["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            format!(
                "{} {}",
                a["name"].as_str().unwrap(),
                a["state"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn pause_one_start_another_then_continue_same_session() {
    let mut w = World::new();
    w.flag("hang-planner");
    w.go("the planner", |w| w.heard_from(F, "planner"));
    assert_eq!(w.on("start", "MV2-003", json!({})), None);
    w.to("MV2-003", "built");
    assert_eq!(w.st(F), "paused");
    w.ok("start", json!({}));
    w.to(F, "built");
    assert_eq!(w.count("brainstorm"), 1);
    let p: Vec<Value> = w
        .calls()
        .into_iter()
        .filter(|x| x["name"] == "planner" && x["f"].as_str().unwrap().contains("mv2-002"))
        .collect();
    assert_eq!(p[1]["resume"], true);
}

#[test]
fn queue_goes_first_and_backlog_can_be_off() {
    let mut w = World::new();
    w.quiet();
    let built = |w: &World| {
        let c = w.r.lock();
        let mut fs: Vec<&Feature> =
            c.s.features
                .values()
                .filter(|f| f.status == "built")
                .collect();
        fs.sort_by(|a, b| a.since.unwrap().total_cmp(&b.since.unwrap()));
        fs.iter().map(|f| f.id.clone()).collect::<Vec<_>>()
    };
    act(&w.r, json!({"action": "pause"}));
    assert_eq!(
        act(
            &w.r,
            json!({"action": "queue", "features": ["MV2-010", "MV2-011", "MV2-003"]})
        ),
        None
    );
    w.on("queue", "MV2-003", json!({"after": ""}));
    w.on("queue", "MV2-011", json!({"after": "MV2-003"}));
    act(&w.r, json!({"action": "resume"}));
    w.go("three tasks", |w| built(w).len() == 3);
    assert_eq!(built(&w), ["MV2-003", "MV2-011", "MV2-010"]);
    w.go("the empty queue", |w| w.phase("queue is empty"));
    assert_eq!(w.st(F), "ready");
}

#[test]
fn limit_does_not_stop_queued_tasks() {
    let mut w = World::new();
    w.only(1);
    w.go("the limit", |w| w.st(F) == "built" && w.phase("limit of 1"));
    w.on("queue", "MV2-003", json!({}));
    w.go("the queued task", |w| {
        w.st("MV2-003") == "built" && w.phase("limit of 1")
    });
}

#[test]
fn dependency_needs_a_yes() {
    let mut w = World::new();
    w.quiet();
    says(w.on("start", "MV2-001", json!({})), "waits for MV2-002");
    assert_eq!(w.st("MV2-001"), "ready");
    assert_eq!(w.on("start", "MV2-001", json!({"force": true})), None);
    w.to("MV2-001", "built");
}

#[test]
fn the_page_gets_every_wait() {
    let mut w = World::new();
    w.quiet();
    let waits = |w: &World| {
        let view = w.r.view();
        let fs = view["features"].as_array().unwrap();
        let f = fs.iter().find(|f| f["id"] == "MV2-001").unwrap();
        (f["depends_on"].clone(), f["waits"].clone())
    };
    assert_eq!(waits(&w), (json!(["MV2-002"]), json!(["MV2-002"])));
    w.r.lock().fm("MV2-001").status = "paused".into();
    assert_eq!(waits(&w), (json!(["MV2-002"]), json!([])));
}

#[test]
fn add_delete_restore() {
    let mut w = World::new();
    assert_eq!(
        act(
            &w.r,
            json!({"action": "add", "title": "My *own* task", "text": "Do {this}", "to": "queue"})
        ),
        None
    );
    w.r.lock().s.auto = false;
    w.to("ADD-001", "built"); // the queue is still ordered first
    assert_eq!(w.r.lock().f("ADD-001").title, "My own task");
    assert!(w.r.lock().s.features.contains_key(F));
    says(act(&w.r, json!({"action": "add", "title": " "})), "title");
    w.ok("delete", json!({}));
    {
        let c = w.r.lock();
        assert!(c.unmet(c.f("MV2-001")).is_empty());
    }
    w.ok("restore", json!({}));
    assert_eq!(w.st(F), "ready");
    w.on("delete", "ADD-001", json!({}));
    w.on("restore", "ADD-001", json!({}));
    assert_eq!(w.st("ADD-001"), "built");
}

/// Adds a task that waits for these.
fn add_waiting(w: &World, to: &str, waits: &Value) -> Option<String> {
    act(
        &w.r,
        json!({"action": "add", "title": "Later", "to": to, "depends_on": waits}),
    )
}

#[test]
fn a_task_added_with_a_wait_starts_after_the_merge() {
    let mut w = World::new();
    w.ctx.set(|c| c.local_commits = false);
    w.quiet();
    leave(&w, false, &[(A, "built", &[])]);
    assert_eq!(add_waiting(&w, "queue", &json!([A])), None);
    let held = |w: &World| {
        assert_eq!(w.st("ADD-001"), "ready");
        assert!(w.r.lock().f("ADD-001").queued);
        let view = w.r.view();
        let shown = view["features"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == "ADD-001")
            .unwrap();
        assert_eq!(shown["waits"], json!([A]));
    };
    looks(&mut w);
    held(&w);
    w.again(false);
    looks(&mut w);
    held(&w);

    assert_eq!(w.on("approve", A, json!({})), None);
    assert_eq!(w.on("merged", A, json!({})), None);
    w.to("ADD-001", "built");
}

#[test]
fn start_now_with_an_open_wait_adds_nothing() {
    let w = World::planned();
    w.ctx.set(|c| c.local_commits = false);
    w.edit(|f| f.status = "building".into());
    let counts = |w: &World| {
        let c = w.r.lock();
        (c.s.features.len(), c.s.order.clone(), c.s.events.len())
    };
    let before = counts(&w);
    assert_eq!(
        add_waiting(&w, "start", &json!([F])).as_deref(),
        Some(
            "A task that waits for others cannot start now. Choose the queue or the backlog, or remove the waits."
        )
    );
    assert_eq!(counts(&w), before);
    assert_eq!((w.st(F), w.f().skip), ("building".into(), None));

    w.edit(|f| f.status = "merged".into());
    assert_eq!(add_waiting(&w, "start", &json!([F])), None);
    assert_eq!(w.st("ADD-001"), "ready");
    assert_eq!(w.st("ADD-002"), "");
}

#[test]
fn start_now_may_build_on_one_finished_task() {
    let w = World::planned();
    w.ctx.set(|c| c.local_commits = true);
    w.edit(|f| f.status = "built".into());
    assert_eq!(add_waiting(&w, "start", &json!([F])), None);
    assert_eq!(w.r.lock().f("ADD-001").depends_on, [F]);
}

#[test]
fn waits_of_a_new_task_are_cleaned() {
    let w = World::planned();
    let waits = |id: &str| w.r.lock().f(id).depends_on.clone();
    assert_eq!(add_waiting(&w, "backlog", &json!([C, "nope", C])), None);
    assert_eq!(waits("ADD-001"), [C]);
    assert!(!w.r.lock().f("ADD-001").queued);

    assert_eq!(add_waiting(&w, "queue", &json!(C)), None);
    assert!(waits("ADD-002").is_empty(), "not a list");
    let plain = json!({"action": "add", "title": "Plain"});
    assert_eq!(act(&w.r, plain), None);
    assert!(waits("ADD-003").is_empty(), "no field");
    let several = json!({"action": "add", "tasks": [{"title": "One"}], "depends_on": [C]});
    assert_eq!(act(&w.r, several), None);
    assert!(waits("ADD-004").is_empty(), "several at once");

    assert_eq!(w.r.view()["add_waits"], json!(true));
}

fn three() -> Value {
    json!([{"title": "First"}, {"title": "The *second*", "text": "in  blue"}, {"title": "Third"}])
}

#[test]
fn a_list_goes_to_the_end_of_the_queue_in_its_order() {
    let mut w = World::new();
    w.quiet();
    act(&w.r, json!({"action": "pause"})); // nothing is built while the order is read
    assert_eq!(w.on("queue", "MV2-010", json!({})), None);
    let tier = w.ctx.cfg().tiers[1].clone();
    let events = w.r.lock().s.events.len();
    assert_eq!(
        act(
            &w.r,
            json!({"action": "add", "tasks": three(), "tier": tier, "to": "queue"})
        ),
        None
    );
    let c = w.r.lock();
    assert_eq!(c.s.events.len(), events + 1);
    assert!(
        c.s.order
            .ends_with(&["MV2-010", "ADD-001", "ADD-002", "ADD-003"].map(String::from))
    );
    for (id, title) in [
        ("ADD-001", "First"),
        ("ADD-002", "The second"),
        ("ADD-003", "Third"),
    ] {
        let f = c.f(id);
        assert_eq!((f.title.as_str(), f.queued), (title, true));
        assert_eq!(f.tier, tier);
    }
    assert!(c.f("ADD-002").line.ends_with("in blue"));
}

#[test]
fn a_list_goes_to_the_top_of_the_backlog_in_its_order() {
    let mut w = World::new();
    w.only(1);
    w.quiet();
    let tasks = json!([{"title": "First"}, {"title": "Second"}]);
    assert_eq!(
        act(
            &w.r,
            json!({"action": "add", "tasks": tasks, "to": "backlog"})
        ),
        None
    );
    {
        let c = w.r.lock();
        assert!(
            c.s.order
                .starts_with(&["ADD-001", "ADD-002"].map(String::from))
        );
        assert!(!c.f("ADD-001").queued && !c.f("ADD-002").queued);
    }
    act(&w.r, json!({"action": "auto", "on": true}));
    w.go("the first of the list", |w| {
        w.st("ADD-001") == "built" && w.phase("limit of 1")
    });
    assert_eq!(w.st("ADD-002"), "ready");
}

#[test]
fn a_list_is_added_whole_or_not_at_all() {
    let w = World::new();
    let now_is = |w: &World| {
        let c = w.r.lock();
        (
            c.s.features.keys().cloned().collect::<Vec<_>>(),
            c.s.order.clone(),
            c.s.events.len(),
        )
    };
    let before = now_is(&w);
    for (tasks, why) in [
        (
            json!([{"title": "Fine"}, {"title": " * "}]),
            "Task 2 has no title",
        ),
        (json!([]), "at least one"),
        (json!("x"), "at least one"),
    ] {
        says(act(&w.r, json!({"action": "add", "tasks": tasks})), why);
        assert_eq!(now_is(&w), before);
    }
    assert_eq!(
        act(
            &w.r,
            json!({"action": "add", "tasks": three(), "to": "start"})
        ),
        None
    );
    {
        let c = w.r.lock();
        for id in ["ADD-001", "ADD-002", "ADD-003"] {
            assert!(c.f(id).queued && !c.f(id).now);
        }
    }
    assert_eq!(
        act(
            &w.r,
            json!({"action": "add", "title": "At once", "to": "start"})
        ),
        None
    );
    assert!(w.r.lock().f("ADD-004").now);
}

/// Put lines into the requirements file, above the items that should be built later.
fn write_items(w: &World, lines: &str) {
    let file = w.ctx.requirements();
    let text = fs::read_to_string(&file).unwrap();
    let at = "## Should have (2)";
    fs::write(&file, text.replace(at, &format!("{lines}\n{at}"))).unwrap();
}

fn offers(w: &World) -> Vec<String> {
    w.r.view()["offers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().into())
        .collect()
}

fn include(w: &World, ids: &[&str]) -> Option<String> {
    act(&w.r, json!({"action": "include", "ids": ids}))
}

fn events_from_list(w: &World) -> Vec<String> {
    let all = w.r.lock().s.events.clone();
    all.into_iter()
        .filter(|e| e.contains("from the requirements list"))
        .collect()
}

#[test]
fn new_list_item_is_offered_and_added_to_the_end() {
    let mut w = World::new();
    w.quiet();
    assert!(offers(&w).is_empty(), "the first run took every item");
    write_items(&w, "- **SHOP-12 Pay by invoice** Customers can pay later");
    assert_eq!(
        w.r.view()["offers"],
        json!([{"id": "SHOP-12", "title": "Pay by invoice", "tier": "Must have"}])
    );
    let calls = w.calls().len();
    assert_eq!(include(&w, &["SHOP-12"]), None);
    let f = w.r.lock().f("SHOP-12").clone();
    assert_eq!(
        (
            f.title.as_str(),
            f.tier.as_str(),
            f.status.as_str(),
            f.queued
        ),
        ("Pay by invoice", "Must have", "ready", false)
    );
    assert_eq!(f.line, "**SHOP-12 Pay by invoice** Customers can pay later");
    assert_eq!(w.r.lock().s.order.last().unwrap(), "SHOP-12");
    assert!(offers(&w).is_empty());
    assert_eq!(w.calls().len(), calls, "adding starts no agent");
    w.again(true);
    assert_eq!(w.st("SHOP-12"), "ready");
    assert!(offers(&w).is_empty());
}

#[test]
fn several_new_items_are_added_once_each_in_the_order_of_the_file() {
    let mut w = World::new();
    w.quiet();
    write_items(
        &w,
        "- **SHOP-13 Export** first\n- **SHOP-12 Pay** second\n- **SHOP-13 Again** third",
    );
    let file = w.ctx.requirements();
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text + "- **SHOP-12 Later** fourth\n").unwrap();
    assert_eq!(offers(&w), ["SHOP-13", "SHOP-12"]);
    let before = w.r.lock().s.order.clone();
    assert_eq!(include(&w, &["SHOP-12", "SHOP-13"]), None);
    let c = w.r.lock();
    assert_eq!(c.s.order[..before.len()], before[..]);
    assert_eq!(c.s.order[before.len()..], ["SHOP-13", "SHOP-12"]);
    assert_eq!(c.f("SHOP-13").title, "Export");
    assert_eq!(c.f("SHOP-12").tier, "Must have");
    drop(c);
    let events = events_from_list(&w);
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].ends_with("Added by you from the requirements list: SHOP-13, SHOP-12"));
}

#[test]
fn two_presses_at_once_add_one_task() {
    let mut w = World::new();
    w.quiet();
    write_items(&w, "- **SHOP-12 Pay** later");
    let press = || {
        let r = w.r.clone();
        spawn(move || act(&r, json!({"action": "include", "ids": ["SHOP-12"]})))
    };
    let (a, b) = (press(), press());
    let got = [a.join().unwrap(), b.join().unwrap()];
    assert_eq!(got.iter().filter(|x| x.is_none()).count(), 1, "{got:?}");
    says(got.into_iter().flatten().next(), "nothing left");
    let order = w.r.lock().s.order.clone();
    assert_eq!(order.iter().filter(|x| *x == "SHOP-12").count(), 1);
}

#[test]
fn existing_and_deleted_tasks_are_left_alone() {
    let mut w = World::new();
    w.quiet();
    let before = w.f();
    let order = w.r.lock().s.order.clone();
    let file = w.ctx.requirements();
    let text = fs::read_to_string(&file).unwrap();
    fs::write(
        &file,
        text.replace("Two thing** does two", "Changed** other\n  - a point"),
    )
    .unwrap();
    w.on("delete", "MV2-003", json!({}));
    write_items(&w, "- **SHOP-12 Pay** later");
    assert_eq!(offers(&w), ["SHOP-12"]);
    assert_eq!(include(&w, &[F, "MV2-003", "SHOP-12"]), None);
    let f = w.f();
    assert_eq!(
        (f.title, f.line, f.tier, f.status),
        (
            before.title.clone(),
            before.line.clone(),
            before.tier,
            before.status
        )
    );
    assert_eq!(w.r.lock().s.order[..order.len()], order[..]);
    assert_eq!(w.st("MV2-003"), "deleted");
    w.on("restore", "MV2-003", json!({}));
    assert_eq!(w.st("MV2-003"), "ready");
    w.again(true);
    let f = w.f();
    assert_eq!((f.title, f.line), (before.title, before.line));
}

/// The task's text on its page and in *Edit*.
fn shown_text(w: &World, id: &str) -> (Value, Value) {
    let view = w.r.view();
    let all = view["features"].as_array().unwrap();
    let f = all.iter().find(|f| f["id"] == id).unwrap();
    (w.r.task(id)["about"].clone(), f["text"].clone())
}

#[track_caller]
fn brainstorm_gets(w: &mut World, line: &str) {
    w.go("the brainstorm", |w| {
        w.calls()
            .iter()
            .any(|x| x["name"] == "brainstorm" && x["line"] == line)
    });
}

#[test]
fn points_below_an_item_reach_its_page_and_the_brainstorm() {
    let mut w = World::new();
    let file = w.ctx.requirements();
    let text = fs::read_to_string(&file).unwrap();
    let item = "- **MV2-002 Two thing** does two";
    let with_points = format!("{item}\n  - a\n  - b\n  - c");
    fs::write(&file, text.replace(item, &with_points)).unwrap();
    w.quiet();
    let line = "**MV2-002 Two thing** does two\n- a\n- b\n- c";
    assert_eq!(w.f().line, line);
    let words = "does two\n- a\n- b\n- c";
    assert_eq!(shown_text(&w, F), (json!(words), json!(words)));
    let unchanged = json!({"title": "Two thing", "text": words});
    assert_eq!(w.on("edit", F, unchanged), None);
    assert_eq!(w.f().line, line);
    let events = w.r.lock().s.events.clone();
    assert!(
        !events.iter().any(|e| e.contains("edited by you")),
        "{events:?}"
    );
    assert_eq!(w.on("start", F, json!({})), None);
    brainstorm_gets(&mut w, line);
}

#[test]
fn a_new_item_is_added_with_the_lines_below_it() {
    let mut w = World::new();
    w.quiet();
    write_items(
        &w,
        "- **MV2-020 Pay** later\n  - by card\n  - by invoice\n\n  Only for members.",
    );
    assert_eq!(offers(&w), ["MV2-020"]);
    assert_eq!(include(&w, &["MV2-020"]), None);
    let words = "later\n- by card\n- by invoice\n\nOnly for members.";
    let line = format!("**MV2-020 Pay** {words}");
    assert_eq!(w.r.lock().f("MV2-020").line, line);
    assert_eq!(shown_text(&w, "MV2-020"), (json!(words), json!(words)));
    assert_eq!(w.on("start", "MV2-020", json!({})), None);
    brainstorm_gets(&mut w, &line);
}

#[test]
fn only_what_was_shown_and_is_still_listed_is_added() {
    let mut w = World::new();
    w.quiet();
    write_items(&w, "- **SHOP-12 Pay** later");
    let file = w.ctx.requirements();
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("- **SHOP-12 Pay** later\n", "")).unwrap();
    says(include(&w, &["SHOP-12"]), "nothing left");
    write_items(&w, "- **SHOP-13 Export** all\n- **SHOP-14 Import** all");
    assert_eq!(include(&w, &["SHOP-12", "SHOP-13"]), None);
    assert_eq!(w.st("SHOP-12"), "");
    assert_eq!(offers(&w), ["SHOP-14"]);
}

#[test]
fn nothing_is_offered_before_the_list_is_in_order() {
    let mut w = World::new();
    assert!(offers(&w).is_empty());
    says(include(&w, &[F]), "nothing left");
    w.flag("hang-triage");
    w.run();
    w.go("the ordering", |w| !w.d.join("hang-triage").exists());
    assert!(offers(&w).is_empty());
    says(include(&w, &[F]), "nothing left");
    assert_eq!(w.st(F), "");
}

#[test]
fn missing_list_offers_nothing() {
    let mut w = World::new();
    w.quiet();
    fs::remove_file(w.ctx.requirements()).unwrap();
    assert!(offers(&w).is_empty());
    says(include(&w, &[F]), "nothing left");
}

#[test]
fn items_written_after_an_empty_first_run_are_offered() {
    let mut w = World::new();
    fs::write(w.ctx.requirements(), "# Reqs\n## Must have\n").unwrap();
    w.quiet();
    fs::write(
        w.ctx.requirements(),
        "## Must have\n- **SHOP-12 Pay** later\n",
    )
    .unwrap();
    assert_eq!(offers(&w), ["SHOP-12"]);
}

#[test]
fn project_without_a_list_offers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().canonicalize().unwrap();
    let mut ctx = ctx(&d);
    let mut project = (*ctx.project).clone();
    project.requirements = String::new();
    ctx.project = Arc::new(project);
    let r = Runner::new(Arc::new(ctx), Scripted::new(&d), true).unwrap();
    let mut done = Feature::new("QUEUE", "Order the build queue", "", "", &[]);
    done.steps
        .insert("triage".into(), json!({"status": "done"}));
    r.lock().s.triage = Some(done);
    assert_eq!(r.view()["offers"], json!([]));
}

/// What an edit can change.
fn editable(w: &World, fid: &str) -> (String, String, String, String, Vec<String>) {
    let f = w.r.lock().f(fid).clone();
    (f.title, f.line, f.slug, f.tier, f.depends_on)
}

#[test]
fn edited_words_priority_and_waits_are_used() {
    let mut w = World::new();
    w.quiet();
    let edit = json!({"title": "New *name*", "text": "First\nsecond", "tier": "Should have",
        "depends_on": ["MV2-010", "nope", "MV2-010"]});
    assert_eq!(w.on("edit", "MV2-003", edit), None);
    let line = "**MV2-003 New name**\nFirst\nsecond";
    let want = (
        "New name".to_string(),
        line.to_string(),
        "mv2-003-new-name".to_string(),
        "Should have".to_string(),
        vec!["MV2-010".to_string()],
    );
    assert_eq!(editable(&w, "MV2-003"), want);
    let view = w.r.view();
    let shown = view["features"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == "MV2-003")
        .unwrap();
    assert_eq!(shown["depends_on"], json!(["MV2-010"]));
    assert_eq!(shown["waits"], json!(["MV2-010"]));

    w.again(true);
    assert_eq!(editable(&w, "MV2-003"), want, "after a restart");
    w.again(false);

    says(w.on("start", "MV2-003", json!({})), "waits for MV2-010");
    assert_eq!(w.on("edit", "MV2-003", json!({"depends_on": []})), None);
    assert_eq!(w.on("start", "MV2-003", json!({})), None);
    w.to("MV2-003", "built");
    let branch = w.r.lock().f("MV2-003").env.clone().unwrap().branch;
    assert_eq!(branch, "feat/mv2-003-new-name");
    assert!(
        w.calls()
            .iter()
            .any(|x| x["name"] == "brainstorm" && x["line"] == line)
    );
}

#[test]
fn lines_of_a_description_are_kept() {
    let mut w = World::new();
    w.quiet();
    let text = "- one\n  - sub\n\n- two";
    let add = json!({"action": "add", "title": "My\ntask", "text": text, "to": "backlog"});
    assert_eq!(act(&w.r, add), None);
    let line = format!("**ADD-001 My task**\n{text}");
    assert_eq!(w.r.lock().f("ADD-001").title, "My task");
    assert_eq!(w.r.lock().f("ADD-001").line, line);
    let view = w.r.view();
    let shown = view["features"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == "ADD-001")
        .unwrap();
    assert_eq!(shown["text"], text);

    let events = w.r.lock().s.events.len();
    let same = json!({"title": "My task", "text": text});
    assert_eq!(w.on("edit", "ADD-001", same), None);
    assert_eq!(w.r.lock().f("ADD-001").line, line);
    assert_eq!(w.r.lock().s.events.len(), events);

    let joined = json!({"text": "- one - sub - two"});
    assert_eq!(w.on("edit", "ADD-001", joined), None);
    assert_eq!(
        w.r.lock().f("ADD-001").line,
        "**ADD-001 My task** - one - sub - two"
    );
}

#[test]
fn a_refused_edit_saves_nothing() {
    let mut w = World::new();
    w.quiet();
    // MV2-001 waits for MV2-002 already
    assert_eq!(
        w.on("edit", "MV2-003", json!({"depends_on": ["MV2-001"]})),
        None
    );
    let circle = "wait for each other";
    for (fid, bad, why) in [
        ("MV2-002", json!({"depends_on": ["MV2-001"]}), circle),
        ("MV2-002", json!({"depends_on": ["MV2-003"]}), circle),
        ("MV2-002", json!({"depends_on": ["MV2-002"]}), circle),
        (
            "MV2-002",
            json!({"title": " ** "}),
            "Give the task a title.",
        ),
        (
            "MV2-002",
            json!({"tier": "Whenever"}),
            "priority does not exist",
        ),
    ] {
        let before = editable(&w, fid);
        let edit = midas::util::merged(
            json!({"title": "Other", "text": "Other", "tier": "Could have"}),
            bad.clone(),
        );
        says(w.on("edit", fid, edit), why);
        assert_eq!(editable(&w, fid), before, "{bad}");
    }
}

#[test]
fn a_circle_made_by_agents_does_not_block_edits() {
    let mut w = World::new();
    w.quiet();
    w.edit(|f| f.depends_on = vec!["MV2-001".into()]);
    w.ok("edit", json!({"tier": "Could have"}));
    w.ok("edit", json!({"depends_on": ["MV2-001", "MV2-003"]}));
    w.ok("edit", json!({"depends_on": []}));
    assert!(w.f().depends_on.is_empty());
}

#[test]
fn words_are_fixed_once_agents_have_read_them() {
    let mut w = World::new();
    w.held("planner");
    let before = editable(&w, F);
    says(
        w.act("edit", json!({"title": "Other", "tier": "Could have"})),
        "Agents have read",
    );
    assert_eq!(editable(&w, F), before);
    let f = w.f();
    let broken = midas::panel::words(&f).replacen(' ', "\n", 1);
    says(w.act("edit", json!({"text": broken})), "Agents have read");
    assert_eq!(editable(&w, F), before);
    w.ok(
        "edit",
        json!({"title": format!("  {} ", f.title), "text": midas::panel::words(&f).replace(' ', "  "),
            "tier": "Could have", "depends_on": ["MV2-010"]}),
    );
    let after = editable(&w, F);
    assert_eq!(
        (&after.0, &after.1, &after.2),
        (&before.0, &before.1, &before.2)
    );
    assert_eq!(after.3, "Could have");
    assert_eq!(after.4, ["MV2-010"]);
}

#[test]
fn words_are_fixed_while_building_starts() {
    let mut w = World::new();
    w.quiet();
    w.end(); // nothing picks it up
    w.edit(|f| f.status = "building".into());
    says(w.act("edit", json!({"text": "Other"})), "Agents have read");
}

#[test]
fn a_finished_task_cannot_be_edited() {
    let mut w = World::new();
    w.quiet();
    for status in ["approved", "merged", "already_done", "deleted"] {
        w.edit(|f| f.status = status.into());
        says(w.act("edit", json!({"tier": "Could have"})), "is finished");
    }
}

#[test]
fn a_priority_no_longer_in_the_settings_can_be_kept() {
    let mut w = World::new();
    w.quiet();
    let old = w.f().tier;
    w.ctx.set(|c| c.tiers.retain(|t| *t != old));
    w.ok("edit", json!({"title": "Other", "tier": old}));
    assert_eq!((w.f().title, w.f().tier), ("Other".to_string(), old));
}

#[test]
fn delete_and_hold_while_running() {
    let mut w = World::new();
    w.flag("hang-planner");
    w.quiet();
    w.ok("start", json!({}));
    w.go("the planner", |w| w.heard_from(F, "planner"));
    says(w.act("backlog", json!({})), "Pause it first");
    w.ok("delete", json!({}));
    w.to(F, "deleted");
    w.ok("restore", json!({}));
    assert_eq!(w.st(F), "paused");
}

/// Status, place in the queue and the order.
fn placed(w: &World, fid: &str) -> (String, bool, Vec<String>) {
    let c = w.r.lock();
    let f = c.f(fid);
    (f.status.clone(), f.queued, c.s.order.clone())
}

#[test]
fn restore_puts_a_task_back_where_it_was() {
    let w = World::planned();
    let ids = ["MV2-010", "MV2-011", "MV2-003"];
    for id in ids {
        assert_eq!(w.on("queue", id, json!({})), None);
    }
    for (id, queued) in [("MV2-011", true), (F, false)] {
        let before = placed(&w, id);
        assert_eq!((before.0.as_str(), before.1), ("ready", queued), "{id}");
        assert_eq!(w.on("delete", id, json!({})), None);
        assert_eq!(w.st(id), "deleted");
        assert_eq!(w.on("restore", id, json!({})), None);
        assert_eq!(placed(&w, id), before, "{id}");
    }
}

#[test]
fn several_tasks_come_back_together_though_some_already_did() {
    let w = World::planned();
    let ids = ["MV2-010", F, "MV2-003"];
    assert_eq!(w.on("queue", ids[0], json!({})), None);
    assert_eq!(w.on("queue", ids[2], json!({})), None);
    let all = |w: &World| ids.map(|id| placed(w, id));
    let before = all(&w);
    let many = |kind: &str| act(&w.r, json!({"action": kind, "features": ids}));
    assert_eq!(many("delete"), None);
    assert_eq!(w.on("restore", ids[0], json!({})), None);
    assert_eq!(many("restore"), None);
    assert_eq!(all(&w), before);
}

#[test]
fn a_deleted_task_remembers_the_queue_over_a_restart() {
    let mut w = World::planned();
    w.ok("queue", json!({}));
    w.ok("delete", json!({}));
    w.again(true);
    w.ok("restore", json!({}));
    assert!(w.f().queued);
}

#[test]
fn a_state_from_before_the_queue_was_remembered_still_loads() {
    let mut w = World::planned();
    w.ok("queue", json!({}));
    w.ok("delete", json!({}));
    w.end();
    let file = w.ctx.state();
    let mut s: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let f = s["features"][F].as_object_mut().unwrap();
    assert!(f.remove("was_queued").is_some());
    fs::write(&file, s.to_string()).unwrap();
    w.again(true);
    w.ok("restore", json!({}));
    assert_eq!((w.st(F), w.f().queued), ("ready".into(), false));
}

#[test]
fn restore_while_agents_are_stopping_holds_the_task() {
    let w = World::planned();
    w.edit(|f| f.status = "building".into());
    w.r.lock().current = Some(F.into());
    w.ok("delete", json!({}));
    assert_eq!(
        (w.st(F), w.f().skip),
        ("building".into(), Some("delete".into()))
    );
    w.ok("restore", json!({}));
    assert_eq!(
        (w.st(F), w.f().skip),
        ("building".into(), Some("hold".into()))
    );
}

#[test]
fn restore_at_once_after_deleting_a_running_task() {
    let mut w = World::new();
    w.flag("hang-planner");
    w.quiet();
    w.ok("start", json!({}));
    w.go("the planner", |w| w.heard_from(F, "planner"));
    w.ok("delete", json!({}));
    w.ok("restore", json!({}));
    w.done("paused");
}

#[test]
fn undo_takes_back_only_the_step_it_was_shown_for() {
    let w = World::planned();
    let undo = |of: &str| w.act("reopen", json!({"undo": of}));
    let waits = || {
        let c = w.r.lock();
        c.unmet(c.f("MV2-001"))
    };
    w.edit(|f| f.status = "built".into());
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    let late = Some(format!("{F} has moved on since, so nothing was undone."));
    assert_eq!((undo("approved"), w.st(F)), (late.clone(), "merged".into()));
    assert_eq!((undo("merged"), w.st(F)), (None, "approved".into()));
    assert_eq!(waits(), [F]);
    assert_eq!((undo("approved"), w.st(F)), (None, "built".into()));
    assert_eq!((undo("approved"), w.st(F)), (late, "built".into()));
    w.edit(|f| f.status = "in_progress".into());
    w.ok("approve", json!({}));
    assert_eq!((undo("approved"), w.st(F)), (None, "in_progress".into()));
}

#[test]
fn build_anyway_and_notes_on_waiting_tasks() {
    let mut w = World::new();
    w.flag("exists-brainstorm");
    w.quiet();
    w.ok("start", json!({}));
    w.done("already_done");
    w.ok("start", json!({}));
    w.done("built");
    assert!(w.f().note.contains("build this anyway"));
    act(&w.r, json!({"action": "pause"}));
    w.ok("revise", json!({"text": "one"}));
    w.ok("revise", json!({"text": "two"}));
    assert_eq!(w.f().feedback, ["one\ntwo"]);
    act(&w.r, json!({"action": "resume"}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    w.flag("hang-planner");
    w.on("start", "MV2-003", json!({}));
    w.go("the planner", |w| w.heard_from("MV2-003", "planner"));
    w.on("hold", "MV2-003", json!({}));
    w.to("MV2-003", "paused");
    act(&w.r, json!({"action": "pause"}));
    w.on("queue", "MV2-003", json!({}));
    w.on("revise", "MV2-003", json!({"text": "later"}));
    let g = w.r.lock().f("MV2-003").clone();
    assert_eq!(
        (g.feedback, g.next_round),
        (vec!["later".to_string()], true)
    );
    act(&w.r, json!({"action": "resume"}));
    w.go("its round 1", |w| {
        w.r.read("MV2-003", |f| f.round == 1 && f.status == "built")
    });
}

#[test]
fn approve_then_merged() {
    let mut w = World::new();
    w.quiet();
    let waits = |w: &World| {
        let c = w.r.lock();
        c.unmet(c.f("MV2-001"))
    };
    says(w.act("approve", json!({})), "not finished");
    w.ok("start", json!({}));
    w.done("built");
    says(w.act("merged", json!({})), "Approve");
    assert_eq!(w.st(F), "built");
    w.ok("approve", json!({}));
    assert_eq!(waits(&w), [F]);
    w.ok("merged", json!({}));
    assert_eq!((w.st(F), waits(&w)), ("merged".into(), vec![]));
    for back in ["approved", "built"] {
        w.ok("reopen", json!({}));
        assert_eq!(w.st(F), back);
    }
    for kind in ["approve", "merged", "delete", "restore"] {
        w.ok(kind, json!({}));
    }
    assert_eq!(w.st(F), "merged");
}

#[test]
fn brainstorm_waits_for_ok_and_can_be_changed() {
    let mut w = World::new();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.go("the summary", World::gated);
    ms(400);
    assert_eq!(w.names(), ["brainstorm"]);
    let need = w.r.view()["needs"].clone();
    assert_eq!(
        (
            kinds(&need),
            &need[0]["feature"],
            &need[0]["sum"]["features"]
        ),
        (vec![("approve".into(), true)], &json!(F), &json!(["Do X"]))
    );
    assert_eq!(w.ws.alerts().len(), 1);
    w.ok("change", json!({"text": "why not Y?"}));
    w.go("the new summary", |w| w.names().len() == 2 && w.gated());
    let last = w.calls().pop().unwrap();
    assert!(last["msg"].as_str().unwrap().contains("why not Y?") && last["resume"] == true);
    w.ok("ok", json!({"text": "keep it small"}));
    w.ok("stops", json!({}));
    w.to(F, "built");
    assert!(w.told("planner")[0].contains("keep it small"));
    assert_eq!(w.count("brainstorm"), 2);
}

#[test]
fn no_reply_is_never_a_yes() {
    let mut w = World::new();
    w.ctx.set(|c| {
        (c.stops, c.reply_minutes, c.max_waiting_approvals) =
            (vec!["brainstorm".into()], 0.005, Some(2));
    });
    w.go("two summaries", |w| w.phase("need your OK before"));
    ms(500);
    assert_eq!(
        w.r.lock()
            .s
            .features
            .values()
            .filter(|f| f.status == "waiting")
            .count(),
        2
    );
    assert!(!w.calls().iter().any(|x| x["name"] == "planner"));
    w.ctx.set(|c| c.reply_minutes = 30.0);
    assert_eq!(w.on("ok", "MV2-003", json!({})), None);
    w.to("MV2-003", "built");
    assert_eq!(w.st(F), "waiting");
}

#[test]
fn ok_given_while_stopped_survives_restart() {
    let mut w = World::new();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.go("the summary", World::gated);
    w.again(true);
    assert!(w.gated());
    w.ok("ok", json!({}));
    w.again(false);
    w.to(F, "built");
    assert_eq!(w.count("brainstorm"), 1);
}

#[test]
fn other_stops_inputs_and_skips() {
    let mut w = World::new();
    w.quiet();
    w.ok(
        "stops",
        json!({"stops": ["plan", "build", "checks"], "skips": ["test"]}),
    );
    w.ok("input", json!({"before": "build", "text": "use blue"}));
    w.ok("input", json!({"before": "checks", "text": "tidy up"}));
    w.ok("start", json!({}));
    for step in ["plan", "build", "checks"] {
        w.go(step, |w| w.f().waiting().is_some_and(|g| g.step == step));
        w.ok("ok", json!({}));
    }
    w.to(F, "built");
    let told: Vec<String> = ["BE-1", "FE-1"].iter().flat_map(|a| w.told(a)).collect();
    for x in ["use blue", "tidy up"] {
        assert_eq!(told.iter().filter(|m| m.contains(x)).count(), 2, "{x}");
    }
    assert_eq!(w.count("tester"), 0);
    let f = w.f();
    assert!(
        result(&f)["test"]["incomplete"]
            .as_str()
            .unwrap()
            .contains("skip testing")
            && f.inputs.iter().all(|x| !x.to.is_empty())
    );
}

#[test]
fn redo_from_plan_keeps_brainstorm() {
    let mut w = World::new();
    w.quiet();
    w.ok("start", json!({}));
    w.done("built");
    w.ok("redo", json!({"step": "plan", "text": "simpler"}));
    w.go("it again", |w| w.names().len() >= 9 && w.st(F) == "built");
    assert_eq!((w.count("brainstorm"), w.count("planner")), (1, 2));
    assert!(w.told("planner")[1].contains("simpler"));
}

// ---- steps the user did ----
#[test]
fn marked_build_goes_straight_to_the_checks() {
    let mut w = World::new();
    w.held("BE-1");
    let n = w.calls().len();
    assert_eq!(
        w.can_mark().last().unwrap(),
        &("test", vec!["build", "checks", "test"])
    );
    w.ok(
        "mark",
        json!({"step": "build", "text": "wrote it in VS Code"}),
    );
    ms(300);
    assert_eq!((w.st(F), w.calls().len()), ("paused".into(), n));
    let build = w.step("build");
    assert_eq!(
        (&build["state"], &build["by"], &w.step("checks")["state"]),
        (&json!("done"), &json!("you"), &json!("now"))
    );
    w.ws.fail("backend: ruff", "a:1:1: x");
    w.ok("start", json!({}));
    w.done("built");
    assert_eq!(w.names()[n - 1..], ["BE-1", "tester"]); // the planner of the queue is not in names()
    let said = w.r.lock().by_hand(F);
    assert!(said.contains("did these steps") && said.contains("wrote it in VS Code"));
    assert_eq!(result(&w.f())["by"], json!([]));
}

#[test]
fn marked_to_the_end_is_ready_for_review_without_agents() {
    let mut w = World::new();
    w.held("BE-1");
    let n = w.calls().len();
    w.r.lock().s.paused = Some(IDLE.into());
    w.ok("mark", json!({"step": "test"}));
    let f = w.f();
    assert_eq!(
        (
            f.status.as_str(),
            w.calls().len(),
            &result(&f)["by"],
            &result(&f)["test"]
        ),
        ("built", n, &json!(["checks", "test"]), &json!({}))
    );
    w.r.lock().report();
    assert!(w.report().contains("Checks: done by you") && w.report().contains("Test: done by you"));
    w.ok("unmark", json!({"step": "checks"}));
    let f = w.f();
    assert_eq!(
        (
            f.status.as_str(),
            w.marked(),
            f.result,
            &w.step("checks")["state"]
        ),
        ("paused", vec!["0-build".to_string()], None, &json!("now"))
    );
}

#[test]
fn a_task_that_git_cannot_read_is_not_marked_as_built() {
    let mut w = World::new();
    w.held("BE-1");
    let before = json!(w.f());
    fs::write(PathBuf::from(w.f().env.unwrap().ws).join("broken"), "").unwrap();
    says(w.act("mark", json!({"step": "test"})), "cannot read");
    assert_eq!(json!(w.f()), before);
}

#[test]
fn marked_plan_still_gets_builders_and_undo_brings_the_planner_back() {
    let mut w = World::new();
    w.quiet();
    assert_eq!(
        w.can_mark().iter().map(|x| x.0).collect::<Vec<_>>(),
        ["brainstorm", "plan"]
    );
    says(w.act("mark", json!({"step": "build"})), "cannot");
    w.ok("mark", json!({"step": "plan"}));
    assert_eq!(w.step("setup")["state"], "next");
    w.ok("unmark", json!({"step": "plan"}));
    assert_eq!(w.f().steps.keys().collect::<Vec<_>>(), ["spec"]);
    w.ok("mark", json!({"step": "plan"}));
    w.ok("unmark", json!({"step": "brainstorm"}));
    let f = w.f();
    assert!(f.steps.is_empty() && f.passed.is_empty() && f.marked.is_empty());
    w.ok("mark", json!({"step": "plan"}));
    w.ok("start", json!({}));
    w.done("built");
    assert_eq!(sorted(w.names()), ["BE-1", "FE-1", "tester"]);
    says(w.act("unmark", json!({"step": "plan"})), "instead");
    w.ok("redo", json!({"step": "plan"}));
    w.go("the planner", |w| w.count("planner") == 1);
    w.done("built");
    assert_eq!(w.marked(), ["0-brainstorm"]);
}

#[test]
fn marks_survive_a_restart_and_end_with_the_round() {
    let mut w = World::new();
    w.held("BE-1");
    w.ok("mark", json!({"step": "checks"}));
    assert_eq!(
        w.peek().marked.keys().collect::<Vec<_>>(),
        ["0-build", "0-checks"]
    );
    w.ok("start", json!({}));
    w.done("built");
    assert_eq!(w.names().pop().unwrap(), "tester");
    let f = w.f();
    assert_eq!(
        (&result(&f)["by"], &result(&f)["unchecked"]),
        (&json!(["checks"]), &json!(true))
    );
    let n = w.names().len();
    w.ok("revise", json!({"text": "more"}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    assert_eq!(
        sorted(w.names()[n..].to_vec()),
        ["BE-1-r1", "FE-1-r1", "planner", "tester-r1"]
    );
    assert_eq!(result(&w.f())["by"], json!([]));
}

#[test]
fn a_change_round_with_nothing_to_build() {
    let mut w = World::new();
    w.quiet();
    w.ok("start", json!({}));
    w.done("built");
    let old = w.f().result.unwrap();
    w.edit(|f| {
        (f.round, f.status, f.note, f.skips) = (
            1,
            "failed".into(),
            "the plan has no lanes to build".into(),
            vec!["checks".into(), "test".into()],
        );
        f.steps
            .insert("plan-1".into(), json!({"status": "done", "waves": []}));
        f.trail.push(Trail {
            step: "plan".into(),
            text: String::new(),
            at: now(),
            end: Some(now()),
            held: None,
            held_to: None,
            bad: None,
        });
    });
    let n = w.calls().len();
    assert_eq!(w.can_mark()[0], ("plan", vec!["plan", "build"]));
    w.ok("mark", json!({"step": "plan"}));
    let f = w.f();
    assert_eq!(
        (f.status.as_str(), f.note.as_str(), w.calls().len()),
        ("built", "", n)
    );
    assert_eq!(
        f.result.unwrap(),
        midas::util::merged(old, json!({"answer": "Nothing had to change."}))
    );
}

#[test]
fn a_change_that_needs_no_code_comes_back_for_review() {
    let mut w = World::new();
    w.quiet();
    w.ok("start", json!({}));
    w.done("built");
    let (old, n) = (w.f().result.unwrap(), w.names().len());
    w.flag("nothing-planner");
    w.ok("revise", json!({"text": "Fix this"}));
    w.go("round 1", |w| w.f().round == 1);
    w.done("built");
    assert_eq!(w.names()[n..], ["planner"]);
    assert_eq!(
        w.f().result.unwrap(),
        midas::util::merged(old, json!({"answer": "It already works that way"}))
    );
    assert!(w.ws.alerts().is_empty());
    w.ok("revise", json!({"text": "Now add y"}));
    w.go("round 2", |w| w.f().round == 2);
    w.done("built");
    assert_eq!(w.count("tester-r2"), 1);
    assert!(result(&w.f()).get("answer").is_none());
    // stuck in an earlier version
    w.edit(|f| {
        (f.round, f.status, f.note) = (3, "failed".into(), "the plan has no lanes to build".into());
        f.steps.insert(
            "plan-3".into(),
            json!({"status": "done", "waves": [], "summary": "As decided"}),
        );
    });
    w.r.lock().save();
    let g = w.peek();
    assert_eq!(
        (g.status.as_str(), g.note.as_str(), &result(&g)["answer"]),
        ("built", "", &json!("As decided"))
    );
}

#[test]
fn a_first_plan_without_work_is_still_a_failure() {
    let mut w = World::new();
    w.flag("nothing-planner");
    w.quiet();
    w.ok("start", json!({}));
    w.done("failed");
    assert!(w.f().note.contains("no lanes"));
}

#[test]
fn marking_answers_what_was_waiting() {
    let w = World::new();
    let id = "MV2-900";
    let mut f = Feature::new(id, "T", "Must have", "**MV2-900 T** x", &[]);
    (f.status, f.work, f.env) = (
        "waiting".into(),
        Some(w.d.display().to_string()),
        Some(w.ws.create(id, "t", None).unwrap()),
    );
    f.gate = Some(Gate {
        key: "0-brainstorm".into(),
        step: "brainstorm".into(),
        since: 1.0,
        answer: None,
        text: String::new(),
        n: 0,
    });
    f.steps.insert(
        "spec".into(),
        json!({"status": "done", "verdict": "build", "summary": "S"}),
    );
    {
        let mut c = w.r.lock();
        c.s.features.insert(id.into(), f);
        c.s.order.push(id.into());
    }
    assert_eq!(w.on("mark", id, json!({"step": "brainstorm"})), None);
    let f = w.r.lock().f(id).clone();
    assert_eq!(
        (f.gate.is_none(), f.status.as_str(), f.passed),
        (true, "paused", vec!["0-brainstorm".to_string()])
    );
    w.on("unmark", id, json!({"step": "brainstorm"}));
    let f = w.r.lock().f(id).clone();
    assert_eq!(
        (&f.steps["spec"]["summary"], f.passed.len()),
        (&json!("S"), 0)
    );
}

#[test]
fn message_to_idle_agent_waits_for_its_turn() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-FE-1");
    w.go("the builder", |w| w.heard_from(F, "FE-1"));
    w.ok(
        "message",
        json!({"agent": "tester", "text": "check mobile"}),
    );
    w.ok("message", json!({"agent": "FE-1", "text": "go"}));
    w.to(F, "built");
    assert!(w.told("tester")[0].contains("check mobile"));
}

// ---- changing an answer ----
/// A question of this task that was answered with A without the user.
fn answered(w: &World, id: &str) {
    let mut q = waiting_question(id, "auto", 0.0);
    (q.feature, q.answer) = (F.into(), Some("A".into()));
    w.r.lock().s.questions.push(q);
}

fn answer(w: &World, id: &str, text: &str) -> Option<String> {
    w.act("answer", json!({"id": id, "text": text}))
}

fn question_now(w: &World, id: &str) -> (String, Option<String>) {
    let c = w.r.lock();
    let q = c.s.questions.iter().find(|q| q.id == id).unwrap();
    (q.state.clone(), q.answer.clone())
}

/// Every message to an agent, in full, that holds this.
fn prompts(w: &World, part: &str) -> Vec<String> {
    lines(&w.d.join("told.log"))
        .iter()
        .filter_map(|x| x["msg"].as_str())
        .filter(|x| x.contains(part))
        .map(String::from)
        .collect()
}

const CHANGE_ROUND: &str = "The user now asks for this change";

#[test]
fn changing_an_automatic_answer_starts_a_round_that_names_it() {
    let mut w = World::new();
    w.quiet();
    w.ctx.set(|c| c.reply_minutes = 0.01);
    w.flag("ask-brainstorm");
    w.ok("start", json!({}));
    w.done("built");
    assert!(w.report().contains("Went with: A"));
    let id = w.r.lock().s.questions[0].id.clone();
    assert_eq!(answer(&w, &id, "B"), None);
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    let asked = prompts(&w, CHANGE_ROUND);
    assert!(
        asked[0].contains("Question: A or B? New answer: B"),
        "{asked:?}"
    );
    assert_eq!(question_now(&w, &id), ("answered".into(), Some("B".into())));
    assert!(!w.report().contains("Went with: A"));
}

#[test]
fn the_answer_already_given_or_an_empty_one_changes_nothing() {
    let w = World::planned();
    w.edit(|f| f.status = "built".into());
    answered(&w, "q");
    says(answer(&w, "q", "A"), "already the answer");
    assert!(answer(&w, "q", "").is_some());
    let f = w.f();
    assert_eq!((f.round, f.feedback.len(), f.note.as_str()), (0, 0, ""));
    assert_eq!(question_now(&w, "q"), ("auto".into(), Some("A".into())));
}

#[test]
fn a_finished_task_keeps_its_answers() {
    let w = World::planned();
    answered(&w, "q");
    for status in [
        "merged",
        "deleted",
        "already_done",
        "skipped",
        "in_progress",
    ] {
        w.edit(|f| f.status = status.into());
        says(answer(&w, "q", "B"), "finished or not being built");
        assert_eq!(question_now(&w, "q"), ("auto".into(), Some("A".into())));
        assert_eq!(w.f().note, "", "{status}");
    }
}

#[test]
fn an_answer_is_not_changed_during_a_push_or_after_it_was_dropped() {
    let w = World::planned();
    w.edit(|f| (f.status, f.git.busy) = ("built".into(), true));
    answered(&w, "q");
    says(answer(&w, "q", "B"), "being pushed");
    assert_eq!(question_now(&w, "q"), ("auto".into(), Some("A".into())));
    w.edit(|f| f.git.busy = false);
    w.r.lock().s.questions[0].state = "dropped".into();
    says(answer(&w, "q", "B"), "was dropped");
    assert_eq!(question_now(&w, "q"), ("dropped".into(), Some("A".into())));
}

#[test]
fn two_changes_on_a_built_task_reach_the_planner_in_one_round() {
    let mut w = World::new();
    w.quiet();
    w.ok("start", json!({}));
    w.done("built");
    act(&w.r, json!({"action": "pause"}));
    answered(&w, "one");
    answered(&w, "two");
    assert_eq!(answer(&w, "one", "first"), None);
    assert_eq!(answer(&w, "two", "second"), None);
    act(&w.r, json!({"action": "resume"}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    let asked = prompts(&w, CHANGE_ROUND);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("New answer: first") && asked[0].contains("New answer: second"));
    assert!(!w.f().next_round);
}

#[test]
fn two_changes_on_a_paused_task_wait_for_the_same_round() {
    let mut w = World::new();
    w.held("FE-1");
    answered(&w, "one");
    answered(&w, "two");
    assert_eq!(answer(&w, "one", "first"), None);
    assert_eq!(answer(&w, "two", "second"), None);
    assert_eq!(w.f().feedback.len(), 1);
    w.ok("start", json!({}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    let asked = prompts(&w, CHANGE_ROUND);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("New answer: first") && asked[0].contains("New answer: second"));
    assert!(!w.f().next_round);
}

#[test]
fn a_working_agent_hears_a_changed_answer_at_once() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-FE-1");
    w.go("the builder", |w| w.heard_from(F, "FE-1"));
    answered(&w, "q");
    assert_eq!(answer(&w, "q", "B"), None);
    w.to(F, "built");
    let heard = fs::read_to_string(w.d.join("heard")).unwrap();
    assert!(heard.contains("New answer: B"), "{heard}");
    assert_eq!(w.f().round, 0);
}

#[test]
fn a_brainstorm_on_hold_hears_a_changed_answer_when_it_goes_on() {
    let mut w = World::new();
    w.quiet();
    w.flag("ask-brainstorm");
    w.ok("start", json!({}));
    let id = w.question();
    w.flag("hang-brainstorm");
    assert_eq!(answer(&w, &id, "A"), None);
    w.go("its next turn", |w| !w.d.join("hang-brainstorm").exists());
    w.ok("hold", json!({}));
    w.done("paused");
    assert_eq!(answer(&w, &id, "B"), None);
    w.ok("start", json!({}));
    w.done("built");
    assert!(w.told("brainstorm")[2].contains("New answer: B"));
    assert_eq!(w.f().round, 0);
}

/// On hold in the middle of the brainstorm's turn, with the result written as if it had just finished.
fn held_with_result(w: &mut World, step: &str, result: &Value) {
    w.go("the agent at work", |w| {
        w.f().pending.get(step).is_some_and(|p| p.sent) && !w.d.join("hang-brainstorm").exists()
    });
    w.ok("hold", json!({}));
    w.done("paused");
    let out = w.f().work().join("out/brainstorm.json");
    fs::write(out, result.to_string()).unwrap();
}

#[test]
fn a_finished_result_does_not_hide_a_changed_answer() {
    for result in [
        json!({"status": "done", "verdict": "build", "summary": "old"}),
        json!({"status": "failed", "summary": "old"}),
    ] {
        let mut w = World::new();
        w.quiet();
        w.flag("hang-brainstorm");
        w.ok("start", json!({}));
        held_with_result(&mut w, "spec", &result);
        answered(&w, "q");
        assert_eq!(answer(&w, "q", "B"), None);
        w.ok("start", json!({}));
        w.done("built");
        let told = w.told("brainstorm");
        assert!(told.last().unwrap().contains("New answer: B"), "{result}");
        assert_eq!(told.len(), 2, "{result}");
        let f = w.f();
        assert!(!f.mail.contains_key("brainstorm"), "{result}");
        assert_eq!((f.round, f.next_round), (0, false), "{result}");
    }
}

#[test]
fn a_finished_rework_of_a_summary_does_not_hide_a_changed_answer() {
    let mut w = World::new();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.quiet();
    w.ok("start", json!({}));
    w.go("the summary", World::gated);
    w.flag("hang-brainstorm");
    w.ok("change", json!({"text": "why not Y?"}));
    let result = json!({"status": "done", "verdict": "build", "summary": "old"});
    held_with_result(&mut w, "spec-1", &result);
    answered(&w, "q");
    assert_eq!(answer(&w, "q", "B"), None);
    w.ok("start", json!({}));
    w.go("the new summary", |w| w.gated() && w.f().passed.len() == 1);
    let told = w.told("brainstorm");
    assert!(told.last().unwrap().contains("New answer: B"));
    let f = w.f();
    assert!(!f.mail.contains_key("brainstorm"));
    assert_eq!(f.round, 0);
}

#[test]
fn a_question_in_a_finished_result_is_kept_beside_a_changed_answer() {
    let mut w = World::new();
    w.quiet();
    w.flag("hang-brainstorm");
    w.ok("start", json!({}));
    let result = json!({"status": "question", "questions": [{"question": "C or D?",
        "options": ["C", "D"], "recommended": "C", "on_timeout": "recommended"}]});
    held_with_result(&mut w, "spec", &result);
    answered(&w, "q");
    assert_eq!(answer(&w, "q", "B"), None);
    w.ok("start", json!({}));
    let open = |w: &World| {
        let c = w.r.lock();
        let q = c.s.questions.iter().find(|q| q.state == "open");
        q.map(|q| q.id.clone())
    };
    w.go("the question", |w| open(w).is_some());
    let id = open(&w).unwrap();
    assert_eq!(answer(&w, &id, "D"), None);
    w.done("built");
    let told = w.told("brainstorm");
    assert_eq!(told.len(), 2);
    assert!(told[1].contains("The user says: D"), "{}", told[1]);
    assert!(told[1].contains("New answer: B"), "{}", told[1]);
}

#[test]
fn a_task_that_failed_in_its_brainstorm_keeps_the_change_for_it() {
    let mut w = World::new();
    w.quiet();
    w.flag("budget-brainstorm");
    w.ok("start", json!({}));
    w.done("failed");
    answered(&w, "q");
    assert_eq!(answer(&w, "q", "B"), None);
    let f = w.f();
    assert_eq!((f.status.as_str(), f.round), ("failed", 0));
    assert!(f.mail["brainstorm"][0].contains("New answer: B"));
}

#[test]
fn a_summary_that_waits_goes_back_with_both_changes() {
    let mut w = World::new();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.go("the summary", World::gated);
    act(&w.r, json!({"action": "pause"}));
    answered(&w, "one");
    answered(&w, "two");
    assert_eq!(answer(&w, "one", "first"), None);
    assert_eq!(answer(&w, "two", "second"), None);
    act(&w.r, json!({"action": "resume"}));
    w.go("the new summary", |w| w.gated() && w.f().passed.len() == 1);
    let asked = prompts(&w, "The user read your summary");
    assert!(asked[0].contains("New answer: first") && asked[0].contains("New answer: second"));
    assert_eq!(w.f().round, 0);
}

#[test]
fn old_state_is_upgraded_without_asking_again() {
    let mut w = World::new();
    w.to(F, "built");
    w.end();
    let file = w.ctx.state();
    let mut s: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let new = [
        "stops", "passed", "gate", "inputs", "mail", "skips", "trail", "asks", "git", "marked",
        "from",
    ];
    let ids: Vec<String> = s["features"].as_object().unwrap().keys().cloned().collect();
    for id in &ids {
        for k in &new {
            s["features"][id].as_object_mut().unwrap().remove(*k);
        }
    }
    for k in &new {
        s["triage"].as_object_mut().unwrap().remove(*k);
    }
    let g = &mut s["features"]["MV2-003"];
    (g["status"], g["merged"], g["before"]) = (json!("approved"), json!(true), json!("built"));
    fs::write(&file, s.to_string()).unwrap();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.again(true);
    assert_eq!(
        (w.f().passed, w.st("MV2-003")),
        (vec!["0-brainstorm".to_string()], "merged".into())
    );
    assert_eq!(w.r.lock().f("MV2-001").stops, ["brainstorm"]);
    assert!(w.r.view().is_object() && w.r.task(F).is_object() && w.r.usage_view().is_object());
}

/// The data folder cannot be written while this lives. It owns its path, so it can be dropped before `World`.
struct Locked(PathBuf);

impl Locked {
    fn new(w: &World) -> Locked {
        let dir = Locked(w.ctx.data.clone());
        dir.mode(0o500);
        assert!(
            fs::write(dir.0.join("probe"), "").is_err(),
            "these tests need a normal user, not root"
        );
        dir
    }
    fn mode(&self, mode: u32) {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        self.mode(0o755);
    }
}

const SAVED_AGAIN: &str = "Program saved the task list again";

fn card(w: &World) -> Value {
    w.r.view()["needs"][0].clone()
}
fn unsaved(w: &World) -> bool {
    w.needs().iter().any(|x| x.0 == "unsaved")
}
/// Alerts come from a thread of their own.
#[track_caller]
fn alerted_once(w: &World) {
    ms(200);
    let a = w.ws.alerts();
    assert!(
        a.len() == 1 && a[0].contains("The task list cannot be saved."),
        "{a:?}"
    );
}
/// Saving works again: the card goes away without a click.
#[track_caller]
fn clears_by_itself(w: &World) {
    until(&w.r, "the card to go", 20, || !unsaved(w));
}

#[test]
fn building_waits_while_the_task_list_cannot_be_saved() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-planner");
    w.watch();
    w.go("the planner", |w| w.heard_from(F, "planner"));
    let locked = Locked::new(&w);
    // this fails to save, and lets the planner finish
    w.ok("message", json!({"agent": "planner", "text": "hello"}));
    assert_eq!(w.needs()[0], ("unsaved".to_string(), true));
    let c = card(&w);
    assert_eq!(
        (&c["file"], &c["text"], &c["fix"]),
        (
            &json!(w.ctx.state()),
            &json!("The folder is read-only, or your user may not write in it."),
            &json!("Make the folder writable for your user.")
        )
    );
    w.go("the plan", |w| w.f().steps.contains_key("plan-0"));
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    says(
        act(&w.r, json!({"action": "retry"})),
        "It still cannot be saved. The folder is read-only",
    );
    ms(500);
    assert_eq!((w.count("BE-1"), w.count("FE-1")), (0, 0));
    assert!(unsaved(&w));
    alerted_once(&w);
    drop(locked);
    clears_by_itself(&w);
    assert!(w.r.lock().s.events.iter().any(|x| x.contains(SAVED_AGAIN)));
    assert!(w.peek().steps.contains_key("plan-0"));
    w.to(F, "built");
}

#[test]
fn checks_wait_while_the_task_list_cannot_be_saved() {
    let mut w = World::new();
    w.only(1);
    let ran = Arc::new(AtomicUsize::new(0));
    let n = ran.clone();
    *w.ws.before_checks.lock().unwrap() = Some(Box::new(move || {
        n.fetch_add(1, Ordering::SeqCst);
    }));
    w.flag("hang-FE-1");
    w.watch();
    w.go("the builder", |w| w.heard_from(F, "FE-1"));
    let before = ran.load(Ordering::SeqCst); // the untouched code was checked already
    let locked = Locked::new(&w);
    w.ok("message", json!({"agent": "FE-1", "text": "hello"}));
    w.go("the checks", |w| w.phase("running lint"));
    ms(300);
    assert_eq!(ran.load(Ordering::SeqCst), before);
    drop(locked);
    w.to(F, "built");
    assert!(ran.load(Ordering::SeqCst) > before);
}

#[test]
fn a_task_is_not_set_up_while_the_task_list_cannot_be_saved() {
    let mut w = World::new();
    w.watch();
    w.quiet();
    let locked = Locked::new(&w);
    w.edit(|f| f.queued = true); // saves nothing, so setting up is the first to find out
    w.go("the setting up", |w| unsaved(w) && w.phase("setting up"));
    ms(300);
    let f = w.f();
    assert!(f.work.is_none() && f.env.is_none());
    drop(locked);
    w.to(F, "built");
}

#[test]
fn start_now_waits_until_the_task_list_can_be_saved() {
    let mut w = World::new();
    w.watch();
    w.quiet();
    let locked = Locked::new(&w);
    w.ok("start", json!({}));
    assert!(unsaved(&w));
    ms(500);
    assert_eq!(w.st(F), "ready");
    assert!(w.names().is_empty());
    drop(locked);
    w.to(F, "built");
}

#[test]
fn a_pause_stays_when_saving_works_again() {
    for off in [false, true] {
        let mut w = World::new();
        if off {
            w.again(true);
        } else {
            act(&w.r, json!({"action": "pause"}));
        }
        let paused = w.r.lock().s.paused.clone();
        assert!(paused.is_some());
        w.watch();
        let locked = Locked::new(&w);
        act(&w.r, json!({"action": "alerts", "on": true}));
        assert!(unsaved(&w), "off: {off}");
        drop(locked);
        clears_by_itself(&w);
        assert_eq!(w.r.lock().s.paused, paused, "off: {off}");
    }
}

#[test]
fn try_again_now_saves_at_once() {
    let w = World::new();
    let locked = Locked::new(&w);
    act(&w.r, json!({"action": "alerts", "on": true}));
    assert!(unsaved(&w));
    drop(locked);
    assert_eq!(act(&w.r, json!({"action": "retry"})), None);
    assert!(!unsaved(&w));
}

#[test]
fn a_new_reason_gives_no_second_alert() {
    let w = World::new();
    let locked = Locked::new(&w);
    act(&w.r, json!({"action": "alerts", "on": true}));
    drop(locked);
    let away = w.d.join("data-away");
    fs::rename(&w.ctx.data, &away).unwrap();
    says(act(&w.r, json!({"action": "retry"})), "The folder is gone.");
    assert_eq!(card(&w)["text"], "The folder is gone.");
    alerted_once(&w);
    fs::rename(&away, &w.ctx.data).unwrap();
    assert_eq!(act(&w.r, json!({"action": "retry"})), None);
}

/// Tasks with notes and an answer, saved, copied to the spare, and the program ended.
fn with_a_spare() -> World {
    let mut w = World::new();
    w.only(1);
    w.flag("ask-brainstorm");
    let id = w.question();
    w.ok("answer", json!({"id": id, "text": "B"}));
    w.done("built");
    w.ok("memo", json!({"text": "café notes"}));
    assert_eq!(w.r.renew_spare(), Ok(true));
    w.end();
    w
}

/// What must come back from the spare copy.
fn kept(w: &World) -> (Vec<String>, String, Vec<Option<String>>) {
    let c = w.r.lock();
    (
        c.s.features.keys().cloned().collect(),
        c.f(F).memo.clone(),
        c.s.questions.iter().map(|q| q.answer.clone()).collect(),
    )
}

fn spare_card(w: &World) -> Option<Value> {
    let needs = w.r.view()["needs"].clone();
    needs
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["kind"] == "spare")
        .cloned()
}

/// Set files aside by an earlier turn of a test are not looked at again.
fn set_aside(w: &World) -> PathBuf {
    let card = spare_card(w).unwrap();
    PathBuf::from(card["file"].as_str().unwrap())
}

#[test]
fn a_damaged_task_list_comes_back_from_the_spare_copy() {
    let mut w = with_a_spare();
    let good = fs::read(w.ctx.state()).unwrap();
    let before = kept(&w);
    assert_eq!(before.1, "café notes");
    assert_eq!(before.2, [Some("B".to_string())]);
    let accent = good.windows(2).position(|x| x == "é".as_bytes()).unwrap();
    for damaged in [
        &good[..good.len() / 2],
        b"",
        &[0; 64],
        &good[..=accent],
        b"[]",
    ] {
        w.end();
        fs::write(w.ctx.state(), damaged).unwrap();
        w.again(true);
        assert_eq!(kept(&w), before);
        assert_eq!(fs::read(set_aside(&w)).unwrap(), damaged);
    }
}

#[test]
fn the_card_about_the_spare_copy_stays_until_it_is_read() {
    let mut w = with_a_spare();
    let made = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let spare = fs::File::options()
        .write(true)
        .open(w.ctx.state_spare())
        .unwrap();
    spare.set_modified(made).unwrap();
    fs::write(w.ctx.state(), "{").unwrap();
    w.again(true);
    let card = spare_card(&w).unwrap();
    assert_eq!(card["copy"], 1_000_000.0);
    assert!(set_aside(&w).starts_with(&w.ctx.data), "{card}");
    assert!(w.needs().contains(&("spare".into(), false)));
    let lines = w.r.lock().s.events.clone();
    let told = lines.iter().filter(|x| x.contains("from the spare copy"));
    assert_eq!(told.count(), 1, "{lines:?}");

    w.again(true);
    assert_eq!(spare_card(&w), Some(card));
    w.ok("spare-seen", json!({}));
    w.ok("spare-seen", json!({}));
    assert_eq!(spare_card(&w), None);
    w.again(true);
    assert_eq!(spare_card(&w), None);
}

#[test]
fn a_missing_task_list_comes_back_from_the_spare_copy() {
    let mut w = with_a_spare();
    fs::remove_file(w.ctx.state()).unwrap();
    w.again(true);
    assert_eq!(spare_card(&w).unwrap()["file"], Value::Null);
    assert_eq!(kept(&w).1, "café notes");
}

#[test]
fn with_both_files_damaged_the_program_does_not_start() {
    let w = with_a_spare();
    fs::write(w.ctx.state(), "{").unwrap();
    fs::write(w.ctx.state_spare(), "[").unwrap();
    let why = Runner::new(w.ctx.clone(), w.ws.clone(), false).unwrap_err();
    for file in [w.ctx.state(), w.ctx.state_spare()] {
        assert!(why.contains(&file.display().to_string()), "{why}");
    }
}

#[test]
fn building_goes_on_after_the_spare_copy_without_a_click() {
    let mut w = World::new();
    w.only(1);
    w.quiet();
    {
        let mut c = w.r.lock();
        c.s.auto = true;
        c.save();
    }
    assert_eq!(w.r.renew_spare(), Ok(true));
    w.end();
    fs::write(w.ctx.state(), "{").unwrap();
    w.again(false);
    w.done("built");
}

#[test]
fn damage_while_the_program_runs_leaves_the_spare_copy() {
    let w = World::new();
    w.r.lock().save();
    assert_eq!(w.r.renew_spare(), Ok(true));
    let spare = fs::read(w.ctx.state_spare()).unwrap();
    fs::write(w.ctx.state(), "{").unwrap();
    says(w.r.renew_spare().err(), "cannot be read");
    assert_eq!(fs::read(w.ctx.state_spare()).unwrap(), spare);
}

#[test]
fn the_spare_copy_is_not_renewed_while_a_merge_is_checked() {
    let w = shop();
    let back = |on: bool| {
        let mut c = w.r.lock();
        c.s.features.get_mut("SHOP-1").unwrap().git.back = on.then(|| midas::state::Move {
            repo: "mimir-backend".into(),
            from: "a".into(),
            to: "b".into(),
        });
        c.save();
    };
    back(true);
    assert_eq!(w.r.renew_spare(), Ok(false));
    assert!(!w.ctx.state_spare().exists());
    back(false);
    assert_eq!(w.r.renew_spare(), Ok(true));
}

#[test]
fn the_spare_copy_appears_by_itself() {
    let mut w = World::planned();
    let old = fs::read_to_string(w.ctx.state()).unwrap();
    assert!(!old.contains("recovered"), "{old}");
    w.watch();
    let spare = w.ctx.state_spare();
    until(&w.r, "the spare copy", 20, || spare.exists());
    assert_eq!(spare_card(&w), None);
}

/// Two tasks whose numbers start alike.
fn shop() -> World {
    let w = World::new();
    for id in ["SHOP-1", "SHOP-12"] {
        let f = Feature::new(id, "Title", "small", "", &[]);
        w.r.lock().s.features.insert(id.into(), f);
    }
    w
}

/// What the task's page gets, without the times.
fn history(w: &World, id: &str) -> Vec<String> {
    w.r.task(id)["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap().get(18..).unwrap().to_string())
        .collect()
}

#[test]
fn a_task_keeps_its_own_history() {
    let mut w = shop();
    {
        let mut c = w.r.lock();
        c.event("SHOP-1: first");
        c.event("SHOP-1: second");
        for n in 0..299 {
            c.event(&format!("SHOP-12: step {n}"));
        }
        c.event("SHOP-12 Title: built. Ready for your review.");
        c.event("Paused: SHOP-1 is stuck");
        c.event("QUEUE: ordered");
    }
    let (one, twelve) = (history(&w, "SHOP-1"), history(&w, "SHOP-12"));
    assert_eq!(one, ["SHOP-1: first", "SHOP-1: second"]);
    assert_eq!(
        (twelve.len(), twelve[0].as_str(), twelve[199].as_str()),
        (
            200,
            "SHOP-12: step 100",
            "SHOP-12 Title: built. Ready for your review."
        )
    );
    {
        let c = w.r.lock();
        assert_eq!(c.s.events.len(), 200);
        for text in ["Paused: SHOP-1 is stuck", "QUEUE: ordered"] {
            assert!(c.s.events.iter().any(|e| e.ends_with(text)), "{text}");
            assert!(
                c.s.features
                    .values()
                    .all(|f| f.events.iter().all(|e| !e.ends_with(text))),
                "{text}"
            );
        }
    }
    w.again(true);
    assert_eq!(history(&w, "SHOP-1"), one);
    assert_eq!(history(&w, "SHOP-12"), twelve);
}

#[test]
fn older_state_gets_its_history_once() {
    let mut w = shop();
    for text in [
        "SHOP-1: first",
        "SHOP-12 Title: built",
        "Paused: SHOP-1 is stuck",
    ] {
        w.r.lock().event(text);
    }
    w.end();
    let file = w.ctx.state();
    let read = || -> Value { serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap() };
    let mut s = read();
    for f in s["features"].as_object_mut().unwrap().values_mut() {
        f.as_object_mut().unwrap().remove("events");
    }
    if let Some(t) = s["triage"].as_object_mut() {
        t.remove("events");
    }
    fs::write(&file, s.to_string()).unwrap();
    w.again(true);
    assert_eq!(history(&w, "SHOP-1"), ["SHOP-1: first"]);
    assert_eq!(history(&w, "SHOP-12"), ["SHOP-12 Title: built"]);

    w.r.lock().event("SHOP-1: second");
    w.again(true);
    assert_eq!(history(&w, "SHOP-1"), ["SHOP-1: first", "SHOP-1: second"]);

    w.end();
    let mut s = read();
    s["features"]["SHOP-1"]["events"] = json!([]);
    fs::write(&file, s.to_string()).unwrap();
    w.again(true);
    assert!(history(&w, "SHOP-1").is_empty());
}

#[test]
fn alerts_only_for_what_needs_you() {
    let mut w = World::new();
    w.only(1);
    act(&w.r, json!({"action": "pause"}));
    act(&w.r, json!({"action": "resume"}));
    w.to(F, "built");
    w.r.lock().note_limit(
        &json!({"unifiedWindows": {"five_hour": {"utilization": 0.95, "resetsAt": now() + 60.0}}}),
    );
    ms(200);
    assert!(w.ws.alerts().is_empty());
    assert_eq!(w.needs(), [("review".to_string(), false)]);
    w.r.lock().pause("Claude is signed out.", false);
    ms(200);
    assert_eq!((w.ws.alerts().len(), w.needs()[0].1), (1, true));
}

#[test]
fn stopped_until_started_and_events() {
    let mut w = World::new();
    w.again(true);
    w.run();
    ms(400);
    assert!(w.calls().is_empty() && w.r.view()["idle"] == true);
    act(&w.r, json!({"action": "resume"}));
    w.to(F, "built");
    act(&w.r, json!({"action": "stop"}));
    let c = w.r.lock();
    let text = c.s.events.join("\n");
    assert!(
        text.contains("Building started by you")
            && text.contains("Building stopped by you")
            && c.relaunch
    );
}

#[test]
fn pause_and_delete_work_while_stopped() {
    let mut w = World::new();
    w.flag("hang-planner");
    w.quiet();
    w.ok("start", json!({}));
    w.go("the planner", |w| w.heard_from(F, "planner"));
    w.end();
    let n = w.calls().len();
    w.again(true);
    w.run();
    assert_eq!(w.st(F), "building");
    w.ok("hold", json!({}));
    assert_eq!(w.st(F), "paused");
    w.edit(|f| f.status = "building".into());
    w.ok("delete", json!({}));
    assert_eq!(w.st(F), "deleted");
    ms(300);
    assert_eq!(w.calls().len(), n);
    w.ok("restore", json!({}));
    w.ok("start", json!({}));
    w.to(F, "built");
}

#[test]
fn notes_are_kept_as_typed() {
    let mut w = World::new();
    w.quiet();
    let text = "  check zq7431 first\n\n  <b>not bold</b> żółć 日本語  \n";
    let memo = |w: &World| w.r.task(F)["memo"].as_str().unwrap().to_string();
    let events = w.r.lock().s.events.len();
    w.ok("memo", json!({"text": text}));
    assert_eq!(memo(&w), text);
    assert_eq!(w.r.task("MV2-003")["memo"], "");
    assert!(!w.r.view().to_string().contains("zq7431"));
    assert_eq!(
        w.r.lock().s.events.len(),
        events,
        "saving notes is no event"
    );
    w.again(true);
    assert_eq!(memo(&w), text);
    for status in [
        "ready",
        "in_progress",
        "paused",
        "waiting",
        "failed",
        "skipped",
        "built",
        "approved",
        "merged",
        "already_done",
        "deleted",
        "building",
    ] {
        w.edit(|f| f.status = status.into());
        w.ok("memo", json!({"text": status}));
        assert_eq!(memo(&w), status);
    }
    w.edit(|f| f.status = "ready".into());

    let full = "ż".repeat(20_000);
    w.ok("memo", json!({"text": full}));
    says(
        w.act("memo", json!({"text": format!("{full}x")})),
        "at most 20,000 characters",
    );
    says(w.act("memo", json!({})), "not possible");
    says(
        w.on("memo", "MV2-999", json!({"text": "x"})),
        "not possible",
    );
    assert_eq!(memo(&w), full);

    w.ok("delete", json!({}));
    w.ok("restore", json!({}));
    assert_eq!(memo(&w), full);

    w.ok("memo", json!({"text": ""}));
    let saved: Value = serde_json::from_str(&fs::read_to_string(w.ctx.state()).unwrap()).unwrap();
    let tasks = saved["features"].as_object().unwrap();
    assert!(tasks.values().all(|f| f.get("memo").is_none()));
    w.again(true);
    assert_eq!(memo(&w), "");
}

/// Every file under a folder whose bytes contain the word. Links are not followed.
fn holding(dir: &std::path::Path, word: &str) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let kind = e.file_type().unwrap();
        if kind.is_dir() {
            out.extend(holding(&e.path(), word));
        } else if kind.is_file()
            && fs::read(e.path())
                .unwrap()
                .windows(word.len())
                .any(|x| x == word.as_bytes())
        {
            out.push(e.path());
        }
    }
    out
}

/// Git in a folder of a test, for what the scripted workspace does not do.
fn git(dir: &std::path::Path, args: &[&str]) {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn notes_never_reach_an_agent() {
    let (private, control) = ("private-zq7431", "control-zq7431");
    let mut w = World::new();
    w.quiet();
    w.ok("memo", json!({"text": private}));
    w.ok("start", json!({}));
    w.done("built");
    for (n, agent) in ["reader", "planner"].into_iter().enumerate() {
        w.ok("explain", json!({"text": control, "agent": agent}));
        w.go("the answer", |w| {
            w.f().asks.len() == n + 1 && w.r.lock().asking.is_empty()
        });
    }
    w.ok("revise", json!({"text": control}));
    w.go("round 1", |w| {
        w.f().round == 1 && w.st(F) == "built" && w.r.lock().current.is_none()
    });

    // a commit message draft needs a repo with something to commit
    let repo = w.d.join(F).join("mimir-backend");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("a.txt"), "1\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["tag", "c0"]);
    fs::write(repo.join("a.txt"), "2\n").unwrap();
    w.ok("draft", json!({"repos": {"mimir-backend": ["a.txt"]}}));
    w.go("the draft", |w| {
        w.f().git.draft.is_some_and(|d| d.state != "working")
    });
    assert_eq!(w.r.renew_spare(), Ok(true));
    w.end();

    let lists = [w.ctx.state(), w.ctx.state_spare()];
    let mut found = holding(&w.d, private);
    assert!(found.contains(&lists[1]), "{found:?}");
    found.retain(|x| !lists.contains(x));
    assert_eq!(found, Vec::<PathBuf>::new());

    // the search is not blind
    let told_log = w.d.join("told.log");
    let found = holding(&w.d, control);
    assert!(found.contains(&told_log), "{found:?}");
    assert!(
        found.iter().any(|x| *x != told_log && !lists.contains(x)),
        "{found:?}"
    );
    let told = lines(&told_log);
    let args = |x: &Value| x["args"].to_string();
    assert!(told.iter().any(|x| args(x).contains("--add-dir")));
    assert!(
        told.iter()
            .any(|x| args(x).contains(r#""--tools","Read,Grep,Glob""#))
    );
    assert!(told.iter().any(|x| {
        args(x).contains(r#""--tools","""#)
            && x["msg"].as_str().unwrap().contains("=== mimir-backend")
    }));
    assert!(fs::read_to_string(w.ctx.state()).unwrap().contains(private));
    assert_eq!(w.f().memo, private);
}

#[test]
fn agents_may_not_read_the_task_list() {
    let mut w = World::new();
    w.only(1);
    w.done("built");
    w.ok("explain", json!({"text": "Why?"}));
    w.go("the answer", |w| {
        w.f().asks.len() == 1 && w.r.lock().asking.is_empty()
    });
    let damaged = w.ctx.data.join("state.damaged-*.json");
    let rules = [
        w.ctx.state(),
        w.ctx.state_tmp(),
        w.ctx.state_spare(),
        w.ctx.state_spare_tmp(),
        damaged,
    ]
    .map(|x| format!("Read(/{})", x.display()));
    assert!(rules.iter().all(|x| x.starts_with("Read(//")), "{rules:?}");
    let (mut readers, mut builders) = (0, 0);
    for call in lines(&w.d.join("told.log")) {
        let args: Vec<&str> = call["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        let Some(i) = args.iter().position(|x| *x == "--settings") else {
            continue;
        };
        let settings: Value = serde_json::from_str(args[i + 1]).unwrap();
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        for rule in &rules {
            assert!(deny.iter().any(|x| x == rule), "{rule} is not in {deny:?}");
        }
        if args.contains(&"--tools") {
            readers += 1;
        } else {
            builders += 1;
        }
    }
    assert!(readers > 0 && builders > 0, "{readers} {builders}");
}

/// About this many seconds: the tests themselves take a moment.
#[track_caller]
fn near(got: f64, expected: f64) {
    assert!(
        (got - expected).abs() < 10.0,
        "{got} seconds, expected about {expected}"
    );
}

/// A question that has waited ten minutes of thirty, then an hour of sleep.
fn asked_then_slept(on_timeout: &str) -> (World, String) {
    let mut w = World::new();
    w.only(1);
    w.ctx.set(|c| c.reply_minutes = 30.0);
    fs::write(w.d.join("ask-brainstorm"), on_timeout).unwrap();
    let id = w.question();
    w.later(600.0);
    w.asleep(3600.0);
    (w, id)
}

#[test]
fn sleep_does_not_use_up_the_time_for_a_question() {
    let (mut w, id) = asked_then_slept("");
    let view = w.r.view();
    let need = &view["needs"][0];
    assert_eq!(need["kind"], "question");
    near(
        need["since"].as_f64().unwrap() - view["now"].as_f64().unwrap(),
        1200.0,
    );
    w.ok("answer", json!({"id": id, "text": "B"}));
    w.to(F, "built");
    assert!(w.told("brainstorm")[1].contains("The user says: B"));
}

#[test]
fn a_question_still_times_out_after_the_time_awake() {
    let (mut w, _) = asked_then_slept("");
    near(w.left(), 1200.0);
    w.later(1260.0);
    w.go("the report", |w| w.report().contains("Went with: A"));
}

#[test]
fn a_question_that_must_not_be_guessed_still_sets_the_task_aside() {
    let (mut w, _) = asked_then_slept("skip");
    near(w.left(), 1200.0);
    w.later(1260.0);
    w.to(F, "waiting");
}

#[test]
fn sleep_does_not_use_up_the_time_for_an_ok() {
    let mut w = World::new();
    w.only(1);
    w.ctx
        .set(|c| (c.stops, c.reply_minutes) = (vec!["brainstorm".into()], 30.0));
    w.go("the summary", World::gated);
    w.later(600.0);
    w.asleep(3600.0);
    ms(500);
    assert_eq!(w.st(F), "building", "it still waits for the OK");
    near(w.waited(), 600.0);
    w.later(1260.0);
    w.to(F, "waiting");
}

/// The first builder at work, waiting for a message.
fn building() -> World {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-BE-1");
    w.go("the builder", |w| w.heard_from(F, "BE-1"));
    w
}

#[test]
fn an_agent_is_not_silent_while_the_computer_sleeps() {
    let mut w = building();
    w.later(60.0);
    w.asleep(3600.0);
    ms(6000); // the watchdog looks every 5 seconds
    assert_eq!(w.error("BE-1"), None);
    w.ok("message", json!({"agent": "BE-1", "text": "go on"}));
    w.to(F, "built");
    assert_eq!(w.count("BE-1"), 1);
}

#[test]
fn an_agent_silent_for_45_minutes_awake_is_ended() {
    let mut w = building();
    w.later(46.0 * 60.0);
    w.go("the watchdog", |w| {
        w.error("BE-1").as_deref() == Some("silent for 45 minutes")
    });
}

fn waiting_question(id: &str, state: &str, deadline: f64) -> Question {
    Question {
        id: id.into(),
        feature: "MV2-003".into(),
        agent: "planner".into(),
        question: "Which?".into(),
        why: String::new(),
        options: vec![],
        recommended: "A".into(),
        on_timeout: "recommended".into(),
        deadline,
        answer: None,
        state: state.into(),
    }
}

#[test]
fn several_sleeps_move_every_open_question_and_nothing_else() {
    let mut w = World::new();
    w.only(1);
    w.ctx.set(|c| c.reply_minutes = 30.0);
    w.flag("ask-brainstorm");
    w.question();
    let (deadline, past) = (now() + 1000.0, now() - 100.0);
    {
        let mut c = w.r.lock();
        for state in ["open", "answered", "auto", "parked"] {
            c.s.questions.push(waiting_question(state, state, deadline));
        }
        c.s.limit.until = Some(past);
    }
    // A real sleep: the wall clock got ahead and the saved times are as they were.
    w.r.lock().clocks.wall -= 600.0;
    w.r.lock().clocks.wall -= 900.0;
    let c = w.r.lock();
    let by_id = |id: &str| c.s.questions.iter().find(|q| q.id == id).unwrap().deadline;
    near(by_id("open"), deadline + 1500.0);
    for id in ["answered", "auto", "parked"] {
        assert!((by_id(id) - deadline).abs() < 1e-3, "{id} moved");
    }
    assert!((c.s.limit.until.unwrap() - past).abs() < 1e-3);
}

#[test]
fn moved_times_are_saved() {
    let mut w = World::new();
    w.only(1);
    w.ctx
        .set(|c| (c.stops, c.reply_minutes) = (vec!["brainstorm".into()], 30.0));
    w.go("the summary", World::gated);
    let (deadline, since) = {
        let mut c = w.r.lock();
        let deadline = now() + 1000.0;
        c.s.questions.push(waiting_question("q", "open", deadline));
        let since = c.f(F).gate.as_ref().unwrap().since - 4000.0;
        c.fm(F).gate.as_mut().unwrap().since = since;
        c.clocks.wall -= 3600.0;
        (deadline, since)
    };
    drop(w.r.lock());
    // Read the file itself: starting again would renew the deadline.
    let saved: Value = serde_json::from_slice(&fs::read(w.ctx.state()).unwrap()).unwrap();
    near(
        saved["questions"][0]["deadline"].as_f64().unwrap(),
        deadline + 3600.0,
    );
    near(
        saved["features"][F]["gate"]["since"].as_f64().unwrap(),
        since + 3600.0,
    );
}

// ---- auto mode ----
fn alone(w: &World, more: Value) {
    let d = midas::util::merged(json!({"action": "auto_mode", "on": true}), more);
    assert_eq!(act(&w.r, d), None);
}
/// The tasks auto mode added itself.
fn own(w: &World) -> Vec<Feature> {
    w.r.lock()
        .s
        .features
        .values()
        .filter(|f| f.made.is_some())
        .cloned()
        .collect()
}
/// Nothing is left but what auto mode finds.
fn all_done(w: &mut World) {
    w.quiet();
    for f in w.r.lock().s.features.values_mut() {
        f.status = "merged".into();
    }
}

#[test]
fn auto_mode_needs_no_ok_after_the_brainstorm() {
    let mut w = World::new();
    w.ctx
        .set(|c| (c.stops, c.max_features_per_run) = (vec!["brainstorm".into()], Some(1)));
    alone(&w, json!({}));
    w.to(F, "built");
    assert!(w.ws.alerts().is_empty(), "nobody is there to be told");
    assert!(w.f().passed.contains(&"0-brainstorm".to_string()));
    assert!(
        !w.names().is_empty() && w.st("MV2-001") != "merged",
        "it never merges by itself"
    );
}

#[test]
fn auto_mode_frees_what_already_waits_and_can_be_turned_off_again() {
    let mut w = World::new();
    w.ctx.set(|c| {
        (c.stops, c.reply_minutes, c.max_waiting_approvals) =
            (vec!["brainstorm".into()], 0.005, Some(2));
    });
    w.go("two summaries", |w| w.phase("need your OK before"));
    w.ctx.set(|c| c.reply_minutes = 30.0);
    alone(&w, json!({"decide": false}));
    ms(300);
    assert_eq!(w.st(F), "waiting", "deciding is a switch of its own");
    alone(
        &w,
        json!({"decide": true, "findings": false, "ideas": false}),
    );
    w.to(F, "built");
    w.to("MV2-003", "built");
}

#[test]
fn auto_mode_frees_the_task_that_waits_right_now() {
    let mut w = World::new();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.go("the summary", World::gated);
    alone(&w, json!({}));
    w.to(F, "built");
    assert_eq!(w.count("brainstorm"), 1);
}

#[test]
fn auto_mode_does_not_set_aside_a_task_that_waited_too_long() {
    let mut w = World::new();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.go("the summary", World::gated);
    w.ok("hold", json!({}));
    w.go("on hold", |w| w.st(F) == "paused");
    w.edit(|f| f.gate.as_mut().unwrap().since = 1.0);
    alone(&w, json!({}));
    w.ok("start", json!({}));
    w.to(F, "built");
    let c = w.r.lock();
    assert!(!c.s.events.iter().any(|e| e.contains("set aside")));
}

#[test]
fn auto_mode_still_waits_after_other_steps_the_user_chose() {
    let mut w = World::new();
    w.quiet();
    w.ok("stops", json!({"stops": ["brainstorm", "plan"]}));
    alone(&w, json!({"findings": false, "ideas": false}));
    w.ok("start", json!({}));
    w.go("the plan", |w| {
        w.f().waiting().is_some_and(|g| g.step == "plan")
    });
}

#[test]
fn auto_mode_takes_the_recommended_answer_but_never_a_risky_one() {
    let mut w = World::new();
    w.only(1);
    fs::write(w.d.join("ask-planner"), "").unwrap();
    alone(&w, json!({}));
    w.to(F, "built");
    assert!(w.told("planner")[1].contains("Go with your recommendation: A"));
    assert!(w.ws.alerts().is_empty());

    let mut w = World::new();
    fs::write(w.d.join("ask-planner"), "skip").unwrap();
    alone(&w, json!({}));
    w.to(F, "waiting");
    assert_eq!(w.r.lock().s.questions[0].state, "parked");
}

#[test]
fn auto_mode_adds_ideas_only_when_nothing_is_left_and_stops_at_its_limit() {
    let mut w = World::new();
    all_done(&mut w);
    ms(300);
    assert!(own(&w).is_empty(), "it is off until the user turns it on");
    alone(&w, json!({"findings": false, "most": 2}));
    w.go("its limit", |w| {
        w.phase("that auto mode added are not merged")
    });
    let mine = own(&w);
    assert_eq!(mine.len(), 2, "{mine:?}");
    assert!(mine.iter().all(|f| f.status == "built"));
    assert!(mine[0].line.ends_with("\nDo *it*\nwell") && mine[0].tier == "Should have");
    assert!(mine[1].title.ends_with(" b") && mine[1].tier == "Must have");
    let asked = w.told("ideas-r0").len() + w.told("ideas").len();
    let calls = w
        .calls()
        .iter()
        .filter(|x| x["name"].as_str().unwrap().starts_with("ideas"))
        .count();
    assert_eq!((asked, calls), (1, 1));
    // dealing with them makes room for more, by a fresh agent
    for f in &mine {
        assert_eq!(w.on("approve", &f.id, json!({})), None);
        assert_eq!(w.on("merged", &f.id, json!({})), None);
    }
    w.go("the next batch", |w| own(w).len() == 4);
}

#[test]
fn auto_mode_rests_when_there_is_nothing_worth_building() {
    let mut w = World::new();
    all_done(&mut w);
    w.flag("none-ideas");
    alone(&w, json!({"findings": false}));
    rests(&mut w, "nothing new is worth building");
}

#[test]
fn auto_mode_rests_when_looking_for_ideas_fails() {
    let mut w = World::new();
    all_done(&mut w);
    fs::write(w.d.join("ask-ideas"), "skip").unwrap();
    alone(&w, json!({"findings": false}));
    rests(&mut w, "did not work this time");
}

/// It says so once, and then costs nothing more.
#[track_caller]
fn rests(w: &mut World, said: &str) {
    let heard = |w: &World| {
        let c = w.r.lock();
        c.s.events.iter().filter(|e| e.contains(said)).count()
    };
    w.go(said, |w| heard(w) == 1 && w.phase("waiting: "));
    let n = w.calls().len();
    ms(400);
    assert_eq!((w.calls().len(), own(w).len()), (n, 0));
    assert!(w.r.lock().s.questions.is_empty());
    alone(w, json!({"findings": true})); // it wakes the loop, and may look again
    w.go("another look", |w| w.calls().len() > n || heard(w) > 1);
}

#[test]
fn auto_mode_makes_one_task_of_the_findings_and_not_twice() {
    let mut w = World::new();
    w.go("a queue", |w| w.st(F) == "built");
    // two runs that opened the same file again and again
    let logs = w.f().work().join("logs");
    let read = json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "t", "name": "Read", "input": {"file_path": "/a/b.rs"}}]}});
    let mut log = vec![
        json!({"type": "autobuild", "at": now(), "step": "plan-0"}),
        json!({"type": "system", "subtype": "init", "session_id": "s"}),
    ];
    for i in 0..9 {
        let mut r = read.clone();
        r["message"]["id"] = json!(format!("m{i}"));
        r["message"]["content"][0]["id"] = json!(format!("t{i}"));
        log.push(r);
    }
    let log: Vec<String> = log.iter().map(Value::to_string).collect();
    fs::write(logs.join("planner-x.jsonl"), log.join("\n") + "\n").unwrap();
    all_done(&mut w);
    alone(&w, json!({"ideas": false}));
    w.go("its task", |w| {
        own(w).first().is_some_and(|f| f.status == "built")
    });
    let mine = own(&w);
    assert!(mine[0].line.contains("the same files again and again"));
    assert_eq!(mine[0].made.as_deref(), Some("findings"));
    w.go("nothing more", |w| w.phase("waiting: "));
    assert_eq!(own(&w).len(), 1);
    w.again(false);
    w.go("nothing more after a restart", |w| w.phase("waiting: "));
    assert_eq!(own(&w).len(), 1);
}

#[test]
fn auto_mode_is_checked_and_kept() {
    let mut w = World::new();
    for bad in [json!(0), json!(51), json!("ten"), json!(1.5)] {
        says(
            act(&w.r, json!({"action": "auto_mode", "most": bad})),
            "whole number",
        );
    }
    alone(&w, json!({"most": 3, "ideas": false}));
    w.again(true);
    let a = w.r.view()["auto_mode"].clone();
    assert_eq!(
        (&a["on"], &a["most"], &a["ideas"], &a["findings"]),
        (&json!(true), &json!(3), &json!(false), &json!(true))
    );
}

// ---- daily spending limit ----
fn daily(w: &World, amount: impl Into<Value>) -> Option<String> {
    act(&w.r, json!({"action": "daily", "limit": amount.into()}))
}
fn paused(w: &World) -> Option<String> {
    w.r.lock().s.paused.clone()
}
fn hit(w: &World) -> Option<String> {
    w.r.lock().s.limit.daily_hit.clone()
}
fn today() -> String {
    chrono::Local::now().date_naive().to_string()
}
/// Building has paused at a limit of $0.30, before the builders.
fn at_the_limit() -> World {
    let mut w = World::new();
    w.only(1);
    assert_eq!(daily(&w, "0.3"), None);
    w.go("the limit", |w| paused(w).is_some());
    w
}

#[test]
fn the_daily_limit_holds_the_next_turn_and_pauses_only_once_a_day() {
    let mut w = at_the_limit();
    let text = "Today's spending limit of $0.30 is reached ($0.30 so far). Running agents finish their turn first. Go on to continue without a limit until midnight.";
    assert_eq!(paused(&w).as_deref(), Some(text));
    assert_eq!(w.calls().len(), 3);
    ms(300);
    assert_eq!(w.calls().len(), 3, "no further turn starts");
    assert_eq!(w.ws.alerts().len(), 1, "{:?}", w.ws.alerts());
    assert!(w.r.lock().s.events.iter().any(|e| e.contains(text)));
    assert!(w.needs().contains(&("program".into(), true)));

    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    w.to(F, "built");
    w.r.watch_day();
    assert_eq!((paused(&w), hit(&w)), (None, Some(today())));
}

#[test]
fn starting_a_task_lifts_the_daily_limit_as_well() {
    let mut w = at_the_limit();
    assert_eq!(w.on("start", "MV2-003", json!({})), None);
    w.to("MV2-003", "built");
    w.r.watch_day();
    assert_eq!(paused(&w), None);
}

#[test]
fn approving_with_resume_lifts_the_daily_limit_as_well() {
    let mut w = World::new();
    w.ctx.set(|c| c.stops = vec!["brainstorm".into()]);
    w.only(1);
    assert_eq!(daily(&w, "0.2"), None);
    w.go("the summary", World::gated);
    w.r.watch_day();
    assert!(paused(&w).is_some());
    w.ok("ok", json!({"resume": true}));
    w.to(F, "built");
    w.r.watch_day();
    assert_eq!(paused(&w), None);
}

#[test]
fn running_agents_finish_their_turn_at_the_daily_limit() {
    let mut w = World::new();
    w.only(1);
    w.flag("hang-BE-1");
    assert_eq!(daily(&w, "0.4"), None);
    w.go("the builder", |w| w.heard_from(F, "BE-1"));
    w.go("the limit", |w| {
        w.r.watch_day();
        paused(w).is_some()
    });
    assert!(w.r.lock().live.keys().any(|k| k.1 == "BE-1"));
    w.ok("message", json!({"agent": "BE-1", "text": "hello"}));
    w.go("its end", |w| {
        !w.r.lock().live.keys().any(|k| k.1 == "BE-1")
    });
    ms(300);
    assert_eq!(w.calls().len(), 5, "{:?}", w.names());
}

#[test]
fn the_daily_limit_applies_again_the_next_day() {
    let w = at_the_limit();
    {
        let mut c = w.r.lock();
        c.s.paused = None;
        c.s.limit.daily_hit = Some("2000-01-01".into());
        c.s.limit.daily = Some(0.1); // below what is spent, whatever the builders do meanwhile
    }
    w.r.watch_day();
    assert!(paused(&w).is_some());
    assert_eq!(hit(&w), Some(today()));
}

#[test]
fn changing_the_daily_limit_after_it_paused() {
    let mut w = World::new();
    w.quiet();
    w.r.watch_day(); // ordering the queue has cost $0.10
    assert_eq!(daily(&w, "0.05"), None);
    assert!(paused(&w).unwrap().contains("of $0.05 is reached ($0.10"));
    assert_eq!(hit(&w), Some(today()));

    assert_eq!(daily(&w, "20"), None);
    assert_eq!(
        paused(&w).as_deref(),
        Some(
            "Today's spending limit was reached. It is now $20.00, and $0.10 is spent so far. Go on to continue up to that amount."
        )
    );
    assert_eq!(hit(&w), None);
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    w.r.watch_day();
    assert_eq!(paused(&w), None);

    assert_eq!(daily(&w, "0.05"), None);
    assert!(paused(&w).is_some(), "the new amount held today");
    assert_eq!(daily(&w, "0.08"), None);
    assert!(paused(&w).unwrap().contains("of $0.08 is reached"));
    assert_eq!(daily(&w, ""), None);
    assert_eq!(
        paused(&w).as_deref(),
        Some(
            "Today's spending limit was reached, and you have removed it since. Go on to continue."
        )
    );
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    assert_eq!(daily(&w, "0.05"), None);
    assert_eq!(paused(&w), None, "no second pause that day");
}

#[test]
fn a_pause_of_the_users_own_stays_and_the_daily_limit_follows_it() {
    let mut w = World::new();
    w.quiet();
    w.r.watch_day();
    assert_eq!(act(&w.r, json!({"action": "pause"})), None);
    assert_eq!(daily(&w, "0.05"), None);
    assert_eq!(
        (paused(&w).as_deref(), hit(&w)),
        (Some("you pressed Pause"), None)
    );
    let n = w.calls().len();
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    w.ok("start", json!({}));
    w.go("the limit", |w| hit(w).is_some());
    ms(300);
    assert_eq!(w.calls().len(), n, "the next turn did not start");
}

#[test]
fn the_daily_limit_is_checked_and_kept() {
    let mut w = World::new();
    assert_eq!(daily(&w, 12.25), None);
    for bad in [
        json!("x"),
        json!(-1),
        json!("nan"),
        json!(100_000),
        json!(null),
    ] {
        says(daily(&w, bad), "Give an amount in dollars");
    }
    says(
        act(&w.r, json!({"action": "daily"})),
        "Give an amount in dollars",
    );
    w.again(true);
    assert_eq!(w.r.view()["limit"]["daily"], json!(12.25));
}

#[test]
fn no_daily_limit_pause_without_one_or_while_shutting_down() {
    let mut w = World::new();
    w.quiet();
    w.r.watch_day();
    assert_eq!(paused(&w), None);
    assert!(w.r.view()["limit"].get("daily").is_none());
    w.r.lock().s.limit.daily = Some(0.05);
    w.end();
    w.r.watch_day();
    assert_eq!((paused(&w), hit(&w)), (None, None));
}

// ---- the dependencies of a task that was reopened ----

/// MV2-002, built, approved and marked as merged, in a world whose tasks have dependencies.
/// The queue is left quiet, so that no other task runs.
fn merged_with_deps() -> World {
    let w = built_with_deps();
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    w
}

fn built_with_deps() -> World {
    let mut w = World::new();
    w.flag("own-deps");
    w.quiet();
    w.ok("start", json!({}));
    w.done("built");
    w
}

/// The dependencies in the task's folder.
fn deps(w: &World) -> PathBuf {
    w.d.join(F).join("deps/x")
}

fn copying(t: &Trail) -> bool {
    t.text.contains("copying")
}

/// Holds up each removal until the sender is used or dropped. The receiver hears when one began.
fn hold_removals(w: &World) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (began, heard) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    *w.ws.before_slim.lock().unwrap() = Some(Box::new(move || {
        let _ = began.send(());
        let _ = wait.recv();
    }));
    (heard, go)
}

#[test]
fn dependencies_are_back_before_a_change_round() {
    let mut w = merged_with_deps();
    w.go("the removal", |w| !deps(w).exists());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (at, noted) = (deps(&w), seen.clone());
    *w.ws.before_checks.lock().unwrap() = Some(Box::new(move || {
        noted.lock().unwrap().push(at.exists());
    }));
    w.ok("reopen", json!({}));
    w.ok("revise", json!({"text": "make it blue"}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty() && seen.iter().all(|x| *x), "{seen:?}");
    let trail = w.f().trail;
    let copied = trail.iter().position(copying).unwrap();
    let planned = trail.iter().rposition(|t| t.step == "plan").unwrap();
    assert!(copied < planned, "{trail:?}");
    w.done("built");
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    w.go("the second removal", |w| !deps(w).exists());
}

#[test]
fn undo_waits_for_a_removal_that_is_running() {
    let mut w = built_with_deps();
    let (began, go) = hold_removals(&w);
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    began.recv_timeout(Duration::from_secs(10)).unwrap();
    let planned = w.count("planner");
    w.ok("reopen", json!({"undo": "merged"}));
    w.ok("revise", json!({"text": "make it blue"}));
    ms(300);
    assert_eq!(w.count("planner"), planned);
    go.send(()).unwrap();
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    assert!(w.count("planner") > planned);
    assert!(deps(&w).exists());
}

#[test]
fn a_removal_that_comes_too_late_does_nothing() {
    let w = built_with_deps();
    let (began, go) = hold_removals(&w);
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    began.recv_timeout(Duration::from_secs(10)).unwrap();
    w.ok("reopen", json!({}));
    w.ok("merged", json!({})); // its removal waits for its turn
    w.ok("reopen", json!({}));
    drop(go);
    until(&w.r, "the removal", 10, || {
        !w.ws.deps.lock().unwrap().is_empty()
    });
    ms(300);
    assert_eq!(*w.ws.deps.lock().unwrap(), ["removed"]);
}

#[test]
fn no_agent_starts_if_the_dependencies_cannot_be_copied() {
    let mut w = merged_with_deps();
    w.go("the removal", |w| !deps(w).exists());
    w.flag("no-space");
    let calls = w.calls().len();
    w.ok("reopen", json!({}));
    w.ok("revise", json!({"text": "make it blue"}));
    w.done("failed");
    let note = w.f().note;
    assert!(
        note.contains("could not be copied back") && note.contains("No space left"),
        "{note}"
    );
    assert_eq!(w.calls().len(), calls);
    fs::remove_file(w.d.join("no-space")).unwrap();
    w.ok("queue", json!({}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    assert!(deps(&w).exists());
}

#[test]
fn nothing_is_copied_when_nothing_is_missing() {
    let mut w = built_with_deps();
    w.ok("revise", json!({"text": "make it blue"}));
    w.go("round 1", |w| w.f().round == 1 && w.st(F) == "built");
    assert!(w.ws.deps.lock().unwrap().is_empty());
    assert!(!w.f().trail.iter().any(copying));
}

// ---- all remaining tasks wait for the user ----
const A: &str = "MV2-002";
const B: &str = "MV2-003";
const C: &str = "MV2-010";
const D: &str = "MV2-011";
const E: &str = "MV2-001";

/// A task that is left: id, status and what it waits for.
type Left<'a> = (&'a str, &'a str, &'a [&'a str]);

/// Exactly these tasks are left. All others are merged.
/// `backlog`: it runs by itself.
fn leave(w: &World, backlog: bool, tasks: &[Left]) {
    let mut c = w.r.lock();
    for f in c.s.features.values_mut() {
        f.status = "merged".into();
        f.depends_on.clear();
    }
    for (id, status, waits) in tasks {
        let f = c.fm(id);
        f.status = (*status).into();
        f.depends_on = waits.iter().map(ToString::to_string).collect();
    }
    c.s.auto = backlog;
    c.save(); // wakes the loop
}
/// The loop runs and finds only these tasks.
fn left(tasks: &[Left]) -> World {
    let mut w = World::new();
    w.quiet();
    leave(&w, true, tasks);
    looks(&mut w);
    w
}
/// The loop has looked for work once more and found none.
fn looks(w: &mut World) {
    {
        let mut c = w.r.lock();
        c.phase.clear();
        c.save();
    }
    w.go("another look for work", |w| {
        w.phase("waiting: ") || w.phase("done: ")
    });
    ms(100); // alerts come from a thread of their own
}
fn still(verb: &str, id: &str, title: &str, waits: &str) -> String {
    format!(
        "Building stands still: all remaining tasks wait for others. {verb} {id} {title} first, {waits} for it."
    )
}

#[test]
fn one_alert_when_all_remaining_tasks_wait() {
    let mut w = left(&[(A, "built", &[]), (B, "ready", &[A]), (C, "ready", &[A])]);
    let text = still("Review or merge", A, "Two thing", "2 tasks wait");
    assert_eq!(w.ws.alerts(), [text.as_str()]);
    for _ in 0..3 {
        looks(&mut w);
    }
    w.again(false);
    looks(&mut w);
    assert_eq!(w.ws.alerts(), [text], "also not after a restart");
}

#[test]
fn the_stand_still_alert_names_what_holds_up_the_most() {
    let cases: [(&[Left], String); 5] = [
        (
            &[
                (A, "built", &[]),
                (D, "approved", &[]),
                (B, "ready", &[A]),
                (C, "ready", &[D]),
                (E, "ready", &[D]),
            ],
            still("Merge", D, "Eleven", "2 tasks wait"),
        ),
        (
            &[
                (D, "built", &[]),
                (A, "built", &[]),
                (B, "ready", &[A]),
                (C, "ready", &[B]),
                (E, "ready", &[D]),
            ],
            still("Review or merge", A, "Two thing", "2 tasks wait"),
        ),
        // a tie: the first in the order of the board
        (
            &[
                (D, "built", &[]),
                (A, "built", &[]),
                (B, "ready", &[D]),
                (C, "ready", &[A]),
            ],
            still("Review or merge", A, "Two thing", "1 task waits"),
        ),
        // under way outside Midas
        (
            &[(A, "in_progress", &[]), (B, "ready", &[A])],
            still("Review or merge", A, "Two thing", "1 task waits"),
        ),
        // an unrelated failure does not silence it, and is not forgotten
        (
            &[(A, "built", &[]), (B, "ready", &[A]), (D, "failed", &[])],
            still("Review or merge", A, "Two thing", "1 task waits") + "\n1 other thing needs you.",
        ),
    ];
    for (tasks, text) in cases {
        assert_eq!(left(tasks).ws.alerts(), [text], "{tasks:?}");
    }
}

#[test]
fn no_stand_still_alert_when_no_merge_would_help() {
    let cases: [&[Left]; 5] = [
        &[],
        &[(A, "built", &[]), (B, "approved", &[A])],
        &[(A, "failed", &[]), (B, "ready", &[A])],
        &[
            (A, "built", &[]),
            (B, "paused", &[A]),
            (D, "skipped", &[]),
            (C, "ready", &[B, D]),
        ],
        &[(A, "ready", &[B]), (B, "ready", &[A])],
    ];
    for tasks in cases {
        let w = left(tasks);
        assert!(w.ws.alerts().is_empty(), "{tasks:?} {:?}", w.ws.alerts());
        assert!(!w.r.lock().s.stood_still, "{tasks:?}");
    }
}

#[test]
fn a_new_stand_still_alert_only_after_something_was_built() {
    let mut w = left(&[(A, "built", &[]), (B, "ready", &[A]), (C, "ready", &[B])]);
    assert_eq!(w.ws.alerts().len(), 1);
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    w.to(B, "built");
    looks(&mut w);
    let text = still("Review or merge", B, "Three thing", "1 task waits");
    assert_eq!(w.ws.alerts()[1..], [text]);
}

#[test]
fn no_new_stand_still_alert_after_a_failure() {
    let mut w = left(&[
        (A, "built", &[]),
        (D, "built", &[]),
        (B, "ready", &[A]),
        (C, "ready", &[D]),
    ]);
    assert_eq!(w.ws.alerts().len(), 1);
    w.flag("not-installed");
    w.ok("approve", json!({}));
    w.ok("merged", json!({}));
    w.to(B, "failed");
    looks(&mut w);
    let a = w.ws.alerts();
    assert!(a.len() == 2 && a[1].contains("failed"), "{a:?}");
}

#[test]
fn a_change_round_counts_as_built() {
    let mut w = World::planned();
    w.r.lock().s.stood_still = true;
    w.r.lock().s.paused = None;
    w.ok("start", json!({}));
    w.done("built");
    assert!(!w.r.lock().s.stood_still);
    w.r.lock().s.stood_still = true;
    w.flag("nothing-planner");
    w.ok("revise", json!({"text": "Fix this"}));
    w.go("round 1", |w| w.f().round == 1);
    w.done("built");
    assert!(!w.r.lock().s.stood_still);
}

#[test]
fn an_open_question_or_summary_comes_before_the_stand_still() {
    let tasks: &[Left] = &[(A, "built", &[]), (B, "ready", &[A]), (D, "waiting", &[])];
    let mut w = World::new();
    w.quiet();
    w.r.lock().s.questions.push(Question {
        feature: D.into(),
        ..waiting_question("q1", "open", now() + 900.0)
    });
    leave(&w, true, tasks);
    looks(&mut w);
    assert!(w.ws.alerts().is_empty());
    // the question goes with its task
    assert_eq!(w.on("delete", D, json!({})), None);
    looks(&mut w);
    assert_eq!(w.ws.alerts().len(), 1);

    let mut w = World::new();
    w.quiet();
    w.r.lock().fm(D).gate = Some(Gate {
        key: "0-brainstorm".into(),
        step: "brainstorm".into(),
        since: now(),
        answer: None,
        text: String::new(),
        n: 0,
    });
    leave(&w, true, tasks);
    looks(&mut w);
    assert!(w.ws.alerts().is_empty());
}

#[test]
fn alerts_switched_on_later_do_not_tell_of_an_old_stand_still() {
    let mut w = World::new();
    w.quiet();
    assert_eq!(act(&w.r, json!({"action": "alerts", "on": false})), None);
    leave(&w, true, &[(A, "built", &[]), (B, "ready", &[A])]);
    looks(&mut w);
    assert_eq!(act(&w.r, json!({"action": "alerts", "on": true})), None);
    looks(&mut w);
    assert!(w.ws.alerts().is_empty());
}

#[test]
fn a_backlog_that_may_not_run_does_not_stand_still() {
    let tasks: &[Left] = &[(A, "built", &[]), (B, "ready", &[A])];
    let mut w = World::new();
    w.quiet();
    leave(&w, false, tasks);
    looks(&mut w);
    assert!(w.ws.alerts().is_empty());
    // what the user queued counts all the same
    w.r.lock().fm(B).queued = true;
    looks(&mut w);
    assert_eq!(w.ws.alerts().len(), 1);
}

#[test]
fn the_run_limit_is_not_a_stand_still() {
    let mut w = World::new();
    w.only(1);
    w.go("the limit", |w| w.phase("limit of 1"));
    leave(&w, true, &[(A, "built", &[]), (B, "ready", &[A])]);
    looks(&mut w);
    assert!(w.ws.alerts().is_empty());
}

#[test]
fn no_stand_still_alert_while_midas_pushes() {
    let mut w = World::new();
    w.quiet();
    w.r.lock().fm(A).git.busy = true;
    leave(&w, true, &[(A, "approved", &[]), (B, "ready", &[A])]);
    looks(&mut w);
    assert!(w.ws.alerts().is_empty());
    w.r.lock().fm(A).git.busy = false;
    looks(&mut w);
    assert_eq!(w.ws.alerts().len(), 1);
}

#[test]
fn a_state_without_the_stand_still_loads() {
    let mut w = left(&[(A, "built", &[]), (B, "ready", &[A])]);
    w.end();
    let file = w.ctx.state();
    let mut s: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        s.as_object_mut().unwrap().remove("stood_still"),
        Some(json!(true))
    );
    fs::write(&file, s.to_string()).unwrap();
    w.again(true);
    assert!(!w.r.lock().s.stood_still);
}

/// The next calls to this agent fail in these ways: see `down` in the stand-in for Claude.
fn down(w: &World, agent: &str, how: &str) {
    fs::write(w.d.join(format!("down-{agent}")), how).unwrap();
}

fn away(w: &World) -> bool {
    w.r.lock().s.away.is_some()
}

/// A world with short waits.
fn fast() -> World {
    let w = World::with(|c| c.pace = 0.001);
    w.only(1);
    w
}

/// A world with waits of the usual length, held at the brainstorm that cannot reach Claude.
fn waiting() -> World {
    let mut w = World::new();
    w.only(1);
    down(&w, "brainstorm", "none");
    w.go("the wait", away);
    w
}

fn events(w: &World, part: &str) -> usize {
    let c = w.r.lock();
    c.s.events.iter().filter(|x| x.contains(part)).count()
}

fn until_of(w: &World) -> f64 {
    w.r.lock().s.away.as_ref().unwrap().until
}

fn calls_of(w: &World, agent: &str) -> Vec<Value> {
    w.calls()
        .into_iter()
        .filter(|x| x["name"] == agent)
        .collect()
}

#[test]
fn a_task_waits_through_an_outage_in_one_conversation() {
    let mut w = fast();
    down(&w, "brainstorm", "none none none none none none");
    w.to(F, "built");
    let calls = calls_of(&w, "brainstorm");
    assert_eq!(calls.len(), 7, "{calls:?}");
    for x in &calls[1..] {
        assert_eq!((&x["sid"], &x["resume"]), (&calls[0]["sid"], &json!(true)));
        assert!(x["msg"].as_str().unwrap().contains("You were interrupted"));
    }
    assert_eq!(events(&w, "cannot be reached"), 1);
    assert_eq!(events(&w, "answers again"), 1);
    assert_eq!((events(&w, "failed"), events(&w, "could not run")), (0, 0));
    assert_eq!(ended(&w, "brainstorm"), ["unreachable"; 6]);
}

#[test]
fn an_overloaded_or_broken_service_is_waited_for_too() {
    let mut w = fast();
    down(&w, "brainstorm", "529 503");
    w.to(F, "built");
    assert_eq!(w.count("brainstorm"), 3);
}

#[test]
fn other_errors_still_fail_the_task_at_the_fourth() {
    for how in ["400 400 400 400", "crash crash crash crash"] {
        let mut w = fast();
        down(&w, "brainstorm", how);
        w.to(F, "failed");
        assert_eq!(w.count("brainstorm"), 4, "{how}");
    }
}

#[test]
fn an_outage_between_errors_neither_counts_nor_starts_over() {
    let mut w = fast();
    down(&w, "brainstorm", "400 none 400 none 400");
    w.to(F, "built");
    assert_eq!(w.count("brainstorm"), 6);
    let mut w = fast();
    down(&w, "brainstorm", "400 none 400 none 400 400");
    w.to(F, "failed");
    assert_eq!(w.count("brainstorm"), 6);
}

#[test]
fn try_now_goes_on_at_once() {
    let mut w = waiting();
    let shown = w.r.view()["away"].clone();
    assert!(
        shown["why"].as_str().unwrap().contains("ECONNREFUSED"),
        "{shown}"
    );
    assert!(shown["until"].as_f64().unwrap() > now() + 10.0, "{shown}");
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    w.to(F, "built");
    assert_eq!(w.r.view()["away"], Value::Null);
    assert_eq!(events(&w, "Resumed"), 0);
}

#[test]
fn pause_skip_delete_and_stop_work_during_the_wait() {
    for action in ["hold", "skip", "delete"] {
        let mut w = waiting();
        w.ok(action, json!({}));
        w.go(action, |w| w.r.lock().current.as_deref() != Some(F));
        assert_eq!(w.count("brainstorm"), 1, "{action}");
    }
    let mut w = waiting();
    assert_eq!(act(&w.r, json!({"action": "pause"})), None);
    assert!(w.r.lock().s.paused.is_some());
    let asked = now();
    w.end();
    assert!(now() - asked < 15.0, "stopping waited for the next try");
}

#[test]
fn no_other_task_starts_during_the_wait() {
    let mut w = World::new();
    w.only(2);
    down(&w, "brainstorm", "none");
    w.go("the wait", away);
    let first = w.r.lock().current.clone();
    assert_eq!(first.as_deref(), Some(F));
    assert_eq!(w.st("MV2-003"), "ready");
    assert_eq!(w.r.lock().s.paused, None);
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    w.to(F, "built");
    w.to("MV2-003", "built");
}

#[test]
fn builders_that_fail_together_make_one_wait() {
    let mut w = World::new();
    w.only(1);
    down(&w, "BE-1", "none");
    down(&w, "FE-1", "none");
    w.go("both builders", |w| {
        away(w)
            && w.r.lock().s.features[F].agents.contains_key("FE-1")
            && ["BE-1", "FE-1"].iter().all(|x| {
                w.f().work().join(format!("logs/{x}.jsonl")).exists() && ended(w, x).len() == 1
            })
    });
    assert_eq!(events(&w, "cannot be reached"), 1);
    assert!(until_of(&w) < now() + 31.0);
}

#[test]
fn a_restart_during_the_wait_goes_on_in_the_same_conversation() {
    let mut w = waiting();
    w.again(false);
    assert!(!away(&w));
    w.to(F, "built");
    let calls = calls_of(&w, "brainstorm");
    assert_eq!(
        (&calls[1]["sid"], &calls[1]["resume"]),
        (&calls[0]["sid"], &json!(true))
    );
}

#[test]
fn a_step_stands_still_while_claude_cannot_be_reached() {
    let mut w = waiting();
    let ms_of = |w: &World| w.step("brainstorm")["ms"].as_i64().unwrap();
    w.go("the hold", |w| w.f().trail.iter().any(|t| t.held.is_some()));
    let before = ms_of(&w);
    ms(2500);
    let after = ms_of(&w);
    assert!(after - before < 1500, "{before} became {after}");
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    w.to(F, "built");
}

#[test]
fn an_outage_after_a_usage_limit_is_waited_out_too() {
    let mut w = fast();
    w.flag("limit-brainstorm");
    down(&w, "planner", "none");
    w.to(F, "built");
    assert_eq!(ended(&w, "brainstorm"), ["limit"]);
    assert_eq!(ended(&w, "planner"), ["unreachable"]);
}

#[test]
fn no_wait_stays_behind_when_there_is_nothing_left_to_do() {
    let mut w = waiting();
    w.r.lock().s.auto = false;
    w.ok("delete", json!({}));
    w.go("the task to be left", |w| w.r.lock().current.is_none());
    assert_eq!(act(&w.r, json!({"action": "resume"})), None);
    w.go("no wait", |w| !away(w));
}
