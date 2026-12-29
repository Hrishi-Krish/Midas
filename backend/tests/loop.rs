//! The whole loop with a scripted stand-in for Claude and a scripted outside world. No AI cost, no network, no desktop alerts.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{JoinHandle, sleep, spawn};
use std::time::Duration;

use serde_json::{Value, json};

use common::{Scripted, act, ctx, kinds, says, until};
use midas::config::Ctx;
use midas::runner::{IDLE, Runner};
use midas::state::{Feature, Gate, Trail};
use midas::util::now;
use midas::workspace::Workspace;

const F: &str = "MV2-002";

struct World {
    d: PathBuf,
    ctx: Arc<Ctx>,
    ws: Arc<Scripted>,
    r: Arc<Runner>,
    t: Option<JoinHandle<()>>,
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
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let (ctx, ws) = (Arc::new(ctx(&d)), Scripted::new(&d));
        let r = Runner::new(ctx.clone(), ws.clone(), false).unwrap();
        World {
            d,
            ctx,
            ws,
            r,
            t: None,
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
        if let Some(t) = self.t.take() {
            t.join().unwrap();
        }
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
    let seen = std::cell::RefCell::new(std::collections::HashSet::new());
    w.go("the end", |w| {
        for a in w.r.view()["agents"].as_array().unwrap() {
            seen.borrow_mut().insert(format!(
                "{} {}",
                a["name"].as_str().unwrap(),
                a["state"].as_str().unwrap()
            ));
        }
        if seen.borrow().contains("FE-1 working") {
            w.r.lock().send(&(F.into(), "FE-1".into()), "go on");
        }
        w.st(F) == "built"
    });
    for x in [
        "brainstorm finished",
        "FE-1 working",
        "planner standby",
        "tester upcoming",
    ] {
        assert!(seen.borrow().contains(x), "{x}: {seen:?}");
    }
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
        text.replace("Two thing** does two", "Changed** other"),
    )
    .unwrap();
    w.on("delete", "MV2-003", json!({}));
    write_items(&w, "- **SHOP-12 Pay** later");
    assert_eq!(offers(&w), ["SHOP-12"]);
    assert_eq!(include(&w, &[F, "MV2-003", "SHOP-12"]), None);
    let f = w.f();
    assert_eq!(
        (f.title, f.line, f.tier, f.status),
        (before.title, before.line, before.tier, before.status)
    );
    assert_eq!(w.r.lock().s.order[..order.len()], order[..]);
    assert_eq!(w.st("MV2-003"), "deleted");
    w.on("restore", "MV2-003", json!({}));
    assert_eq!(w.st("MV2-003"), "ready");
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
