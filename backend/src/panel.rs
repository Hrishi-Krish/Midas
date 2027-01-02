//! What the page shows: the agents and what they are for, what needs the user, one task in detail, and its documents.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::project::Project;
use crate::re;
use crate::state::{Feature, State};
use crate::times;
use crate::usage::{Row, Tokens};
use crate::util::{count, field, first, head, list, merged, now, round, strings, whole};

const ROLE: [(&str, &str, &str); 6] = [
    (
        "triage",
        "Queue planner",
        "Puts the features in a sensible build order",
    ),
    (
        "ideas",
        "Idea finder",
        "Looks for the next things worth building, in auto mode",
    ),
    (
        "brainstorm",
        "Brainstormer",
        "Works out exactly what this task should do, using what the project already has",
    ),
    (
        "planner",
        "Planner",
        "Writes the build plan and settles questions from the builders",
    ),
    (
        "tester",
        "Tester",
        "Writes test_cases.md and tries the task on a local build",
    ),
    (
        "reviewer",
        "Reviewer",
        "Reads all changes before they are merged",
    ),
];
/// Steps without AI.
pub const PROGRAM: [(&str, &str); 3] = [
    ("setup", "Set up"),
    ("baseline", "Check the untouched code"),
    ("checks", "Lint, tests and builds"),
];
const DOCS: [(&str, &str); 5] = [
    ("brief.md", "Brief"),
    ("decisions.md", "Decisions"),
    ("plan.md", "Plan"),
    ("test_cases.md", "Test cases"),
    ("research.md", "Research"),
];
/// The path of a task, as the page draws it.
pub const ORDER: [&str; 7] = [
    "setup",
    "brainstorm",
    "plan",
    "build",
    "checks",
    "test",
    "review",
];

/// The last things each agent said, by task and agent.
pub type Logs = HashMap<(String, String), Vec<String>>;

/// The task titles of each lane, from the feature's plan.md.
fn lane_tasks(work: Option<&str>) -> IndexMap<String, Vec<String>> {
    let Some(raw) = work.and_then(|w| std::fs::read_to_string(Path::new(w).join("plan.md")).ok())
    else {
        return IndexMap::new();
    };
    let clean = raw.replace('`', "");
    let titles: HashMap<&str, &str> = re!(r"\*\*([A-Z]+-\d+)\*\*:?\s*(.+)")
        .captures_iter(&clean)
        .map(|m| m.extract::<2>().1.into())
        .collect();
    let mut out = IndexMap::new();
    for m in re!(r"(?m)^\|\s*([A-Z]+-[\w-]+)\s*\|(.+)$").captures_iter(&raw) {
        let names: Vec<String> = re!(r"\b[A-Z]+-\d+\b")
            .find_iter(&m[2])
            .filter_map(|t| titles.get(t.as_str()))
            .map(std::string::ToString::to_string)
            .collect();
        if !names.is_empty() {
            out.insert(m[1].to_string(), names);
        }
    }
    out
}

/// The lanes of a plan that can be built, wave by wave: (lane, repo).
pub fn waves(p: &Project, plan: Option<&Value>) -> Vec<Vec<(String, String)>> {
    let lanes = |w: &Value| {
        w.as_array()
            .into_iter()
            .flatten()
            .map(|x| (field(x, "lane"), field(x, "repo")))
            .filter(|(lane, repo)| !lane.is_empty() && p.has(repo))
            .collect()
    };
    plan.map_or(vec![], |p| list(p, "waves").iter().map(lanes).collect())
}

/// Every lane the planner named, whether it can be built or not.
pub fn planned(plan: &Value) -> Vec<String> {
    list(plan, "waves")
        .iter()
        .flat_map(|w| w.as_array().into_iter().flatten())
        .map(|x| field(x, "lane"))
        .filter(|x| !x.is_empty())
        .collect()
}

/// A stable name per lane: "WEB-1" builds in round 0, "WEB-1-r2" in round 2. Fixes go back to the same agent.
pub fn builder(p: &Project, lane: &str, repo: &str, round: usize) -> String {
    let rest = p
        .of_agent(lane)
        .and_then(|r| lane.strip_prefix(&r.id))
        .map_or(lane, |x| x.trim_start_matches('-'));
    format!(
        "{}-{rest}{}",
        p.id(repo),
        if round > 0 {
            format!("-r{round}")
        } else {
            String::new()
        }
    )
}

struct Lane {
    name: String,
    id: String,
    repo: String,
}

fn lanes_of(p: &Project, f: &Feature, r: usize) -> Vec<Lane> {
    waves(p, f.plan(r))
        .into_iter()
        .flatten()
        .map(|(lane, repo)| Lane {
            name: builder(p, &lane, &repo, r),
            id: lane,
            repo,
        })
        .collect()
}

fn describe(p: &Project, work: Option<&str>, name: &str, lanes: &[Lane]) -> (String, String) {
    let kind = name.split('-').next().unwrap_or(name);
    if let Some(r) = ROLE.iter().find(|r| r.0 == name || r.0 == kind) {
        return (r.1.into(), r.2.into());
    }
    let side = p.of_agent(name).map_or("Project", |r| &r.name);
    let low = side.to_lowercase();
    if name.ends_with("-fix") {
        return (
            format!("{side} fixer"),
            format!("Fixes {low} problems found by the checks and tests"),
        );
    }
    let lane = lanes
        .iter()
        .find(|l| l.name == name)
        .map_or(name, |l| &l.id);
    let what = lane_tasks(work).get(lane).map_or_else(
        || format!("Builds the {low} part of this task"),
        |t| format!("Builds: {}", t.join("; ")),
    );
    (
        format!(
            "{side} builder {}",
            name.split_once('-').map_or(name, |x| x.1)
        ),
        what,
    )
}

/// What the page calls an agent, in a sentence.
pub fn title(p: &Project, agent: &str) -> String {
    describe(p, None, agent, &[]).0.to_lowercase()
}

/// Which agent does a step.
fn owner(key: &str, fixers: &IndexMap<&str, String>, tester: &str) -> Option<String> {
    match key.split('-').next().unwrap_or("") {
        "test" => Some(tester.into()),
        "build" => key.splitn(4, '-').nth(3).map(String::from),
        "fix" => fixers
            .iter()
            .find(|(repo, _)| key.ends_with(*repo))
            .map(|x| x.1.clone()),
        "spec" => Some("brainstorm".into()),
        "plan" | "decide" => Some("planner".into()),
        "triage" => Some("triage".into()),
        "ideas" => Some("ideas".into()),
        "review" => key.split_once('-').map(|x| format!("reviewer-{}", x.1)),
        _ => None,
    }
}

/// Every agent of a task with its state, reason and last result, and those still to come.
pub fn agents(f: &Feature, s: &State, logs: &Logs) -> Vec<Value> {
    let r = f.round;
    let p = &*s.project;
    let lanes = lanes_of(p, f, r);
    let mut fixers: IndexMap<&str, String> = p
        .repos
        .iter()
        .map(|x| (x.key.as_str(), format!("{}-fix", x.id)))
        .collect();
    for l in &lanes {
        fixers.insert(&l.repo, l.name.clone());
    }
    let tester = if r > 0 {
        format!("tester-r{r}")
    } else {
        "tester".into()
    };
    let who = |k: &String| owner(k, &fixers, &tester);
    let pending: HashSet<String> = f.pending.keys().filter_map(who).collect();
    let deciding = f.pending.keys().any(|k| k.starts_with("decide-"));
    let results: HashMap<String, String> = f
        .steps
        .iter()
        .filter_map(|(k, v)| Some((who(k)?, field(v, "summary"))))
        .collect();
    let asked: HashSet<&str> = s
        .questions
        .iter()
        .filter(|q| q.feature == f.id && open(&q.state))
        .map(|q| q.agent.as_str())
        .collect();
    let gate = f.waiting().map_or("", |g| g.step.as_str());
    let at_gate = |n: &str| match gate {
        "brainstorm" => n == "brainstorm",
        "plan" => n == "planner",
        "build" | "checks" => fixers.values().any(|x| x == n),
        _ => false,
    };
    let over = f.landing() || f.is(&["built", "approved", "merged", "already_done", "deleted"]);
    let mail = |n: &str| f.mail.get(n).map_or(0, Vec::len);
    let mut out = vec![];
    for (n, a) in &f.agents {
        let (name, purpose) = describe(p, f.work.as_deref(), n, &lanes);
        let (state, why) = if asked.contains(n.as_str()) {
            ("you", "Asked you a question".to_string())
        } else if at_gate(n) {
            (
                "you",
                if ["brainstorm", "plan"].contains(&gate) {
                    format!("Its {gate} needs your OK")
                } else {
                    "Its work needs your OK".into()
                },
            )
        } else if a.status == "working" {
            ("working", String::new())
        } else if over && !(f.landing() && pending.contains(n)) {
            ("finished", String::new())
        } else if pending.contains(n) {
            (
                "waiting",
                if f.status != "building" && f.id != "QUEUE" {
                    "This task is on hold".into()
                } else if s.paused.is_some() {
                    "Building is paused".into()
                } else if s.limit.until() > now() {
                    "Claude usage limit reached".into()
                } else if s.away.is_some() {
                    "Claude cannot be reached. Midas tries again by itself".into()
                } else if deciding && n != "planner" {
                    "The planner is settling its question".into()
                } else if let Some(e) = a.error.as_deref().filter(|e| !e.is_empty()) {
                    format!("Trying again after an error: {}", head(e, 200))
                } else {
                    "About to continue".into()
                },
            )
        } else if n == "planner" {
            ("standby", "Called again if a builder has a question".into())
        } else if fixers.values().any(|x| x == n) {
            (
                "standby",
                "Called again if the checks or tests find problems".into(),
            )
        } else if *n == tester {
            ("standby", "Called again to retest fixes".into())
        } else {
            ("finished", String::new())
        };
        out.push(json!({"feature": f.id, "name": n, "title": name, "purpose": purpose, "model": a.model, "status": a.status, "cost": round(a.cost, 2), "state": state, "reason": why,
            "result": results.get(n).cloned().unwrap_or_default(), "mail": mail(n), "log": logs.get(&(f.id.clone(), n.clone())).cloned().unwrap_or_default()}));
    }
    if f.id != "QUEUE" && !over {
        let first = (r == 0).then_some("brainstorm");
        for n in first
            .into_iter()
            .chain(["planner"])
            .chain(lanes.iter().map(|l| l.name.as_str()))
            .chain([tester.as_str()])
        {
            let step = match n {
                "brainstorm" => "brainstorm",
                "planner" => "plan",
                _ if n == tester => "test",
                _ => "build",
            };
            if !f.agents.contains_key(n) && f.mark(step).is_none() {
                let (name, purpose) = describe(p, f.work.as_deref(), n, &lanes);
                out.push(json!({"feature": f.id, "name": n, "title": name, "purpose": purpose, "model": "", "status": "idle", "cost": 0, "state": "upcoming", "reason": "", "result": "", "mail": mail(n), "log": []}));
            }
        }
    }
    out
}

/// A question that still needs an answer.
pub fn open(state: &str) -> bool {
    ["open", "parked"].contains(&state)
}

/// Where a task stands in ORDER.
pub fn place(f: &Feature) -> &str {
    if f.landing() || f.is(&["built", "approved", "merged"]) {
        return "review";
    }
    if let Some(g) = f.waiting() {
        return &g.step;
    }
    if let Some(from) = f
        .from
        .as_ref()
        .filter(|x| !f.trail.iter().any(|t| t.at > x.at))
    {
        return &from.step; // moved by the user, and nothing has run since
    }
    let mut last = f.trail.last().map_or("", |t| t.step.as_str());
    if last.is_empty() {
        // older than the history: go by what is finished
        let done: HashSet<&str> = f
            .steps
            .keys()
            .map(|k| k.split('-').next().unwrap_or(""))
            .collect();
        last = [
            ("test", "test"),
            ("fix", "checks"),
            ("build", "build"),
            ("plan", "plan"),
            ("spec", "brainstorm"),
        ]
        .iter()
        .find(|(k, _)| done.contains(k))
        .map_or("", |x| x.1);
    }
    match last {
        "setup" => "setup",
        _ if f.env.is_none() => "",
        "baseline" => "build",
        "fix" => "checks",
        "you" => "brainstorm",
        other => other,
    }
}

/// The running task: its place on the path, and when the step began.
pub fn progress(f: &Feature) -> Value {
    json!({"at": place(f), "since": f.trail.last().map(|t| t.at), "about": about(f), "gate": f.gate.as_ref().map(|g| &g.step)})
}

/// The requirement without its number and title.
pub fn words(f: &Feature) -> String {
    re!(r"^\*\*.+?\*\*[\s:.]*")
        .replace(&f.line, "")
        .into_owned()
}

pub fn about(f: &Feature) -> String {
    f.steps
        .get("spec")
        .map(|s| field(s, "summary"))
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| words(f))
}

/// What the user approves: short lists from the step that just ended.
fn summary(p: &Project, f: &Feature, step: &str) -> Value {
    let (r, none) = (f.round, json!({}));
    if step == "brainstorm" {
        let o = f.steps.get("spec").unwrap_or(&none);
        let lines = |k: &str| strings(o, k).into_iter().take(8).collect::<Vec<_>>();
        let changes: Vec<Value> = list(o, "changes").iter().filter(|x| x.is_object()).take(12).map(|x| json!({"kind": if x["kind"] == "new" { "new" } else { "changed" }, "what": field(x, "what")})).collect();
        return json!({"text": first(o, &["interpretation", "summary"]), "features": lines("features"), "screens": lines("screens"), "findings": lines("findings"), "reply": field(o, "reply"), "changes": changes, "decisions": lines("decisions")});
    }
    if step == "plan" {
        let (o, tasks) = (f.plan(r).unwrap_or(&none), lane_tasks(f.work.as_deref()));
        let features: Vec<&String> = lanes_of(p, f, r)
            .iter()
            .filter_map(|l| tasks.get(&l.id))
            .flatten()
            .take(12)
            .collect();
        return json!({"text": field(o, "summary"), "reply": field(o, "reply"), "decisions": strings(o, "decisions"), "features": features});
    }
    let done: Vec<&Value> = f
        .steps
        .iter()
        .filter(|(k, _)| {
            k.starts_with(&format!("build-{r}-")) || k.starts_with(&format!("fix-{r}-"))
        })
        .map(|x| x.1)
        .collect();
    let text = if step == "checks" {
        let bad = f
            .trail
            .iter()
            .rev()
            .find_map(|t| t.bad.clone())
            .unwrap_or_default();
        if bad.is_empty() {
            "All checks pass.".into()
        } else {
            format!("Still failing: {}", bad.join(", "))
        }
    } else {
        "The code is written. The checks run next.".to_string()
    };
    let said: Vec<String> = done
        .iter()
        .map(|v| field(v, "summary"))
        .filter(|x| !x.is_empty())
        .collect();
    json!({"text": text, "features": said[said.len().saturating_sub(8)..], "decisions": done.iter().flat_map(|v| strings(v, "decisions")).take(8).collect::<Vec<_>>()})
}

/// Everything that is up to the user. `now`: work is held up until they act. The rest can wait.
pub fn needs(s: &State) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    let mut add = |kind: &str,
                   now: bool,
                   f: Option<&Feature>,
                   text: &str,
                   since: Option<f64>,
                   more: Value| {
        out.push(merged(json!({"kind": kind, "now": now, "feature": f.map(|f| &f.id), "title": f.map_or("", |f| &f.title), "text": text, "since": since}), more));
    };
    if let Some(u) = &s.unsaved {
        let file = u.file.display().to_string();
        let more = json!({"file": file, "fix": u.fix});
        add("unsaved", true, None, &u.reason, None, more); // before all others
    }
    if let Some(x) = &s.recovered {
        let was = if x.file.is_some() {
            "damaged"
        } else {
            "missing"
        };
        let text = format!("The task list was {was}, so Midas went on from its spare copy.");
        let more = json!({"copy": x.copy, "file": x.file});
        add("spare", false, None, &text, Some(x.at), more);
    }
    if let Some(p) = s
        .paused
        .as_deref()
        .filter(|p| !p.starts_with("you pressed") && !p.starts_with("Building is stopped"))
    {
        add("program", true, None, p, None, json!({}));
    }
    for q in s.questions.iter().filter(|q| open(&q.state)) {
        let f = s.features.get(&q.feature);
        if f.is_none_or(|f| f.status != "deleted") {
            add(
                "question",
                true,
                f,
                &q.question,
                Some(q.deadline),
                json!({"q": q, "agent": q.agent, "who": title(&s.project, &q.agent)}),
            );
        }
    }
    for f in s.features.values() {
        let g = f.waiting().filter(|_| f.is(&["building", "waiting"]));
        let approved = f.status == "approved";
        let sum = f.git.sum.as_ref().filter(|_| approved);
        if let Some(g) = g {
            let agent = match g.step.as_str() {
                "brainstorm" => "brainstorm",
                "plan" => "planner",
                _ => "BE-1",
            };
            add(
                "approve",
                true,
                Some(f),
                &format!("Approve the {}", g.step),
                Some(g.since),
                json!({"step": g.step, "sum": summary(&s.project, f, &g.step), "agent": agent}),
            );
        } else if f.status == "failed" {
            add("failed", true, Some(f), &f.note, f.since, json!({}));
        } else if let Some((land, stop)) = f
            .land
            .as_ref()
            .and_then(|l| Some((l, l.stop.as_ref()?)))
            .filter(|_| f.status != "deleted")
        {
            // it stands for the review, save, push and merge entries
            let must = land
                .review
                .as_ref()
                .filter(|_| stop.step == "review")
                .map(|x| x.must.clone())
                .unwrap_or_default();
            let links = f
                .git
                .sum
                .as_ref()
                .filter(|_| ["push", "merge"].contains(&stop.step.as_str()))
                .map(|x| x.links.clone())
                .unwrap_or_default();
            add(
                "land",
                true,
                Some(f),
                &stop.text,
                Some(stop.at),
                json!({"step": stop.step, "must": must, "links": links}),
            );
        } else if let Some(e) = f.git.error.values().next().filter(|_| approved) {
            add("push", true, Some(f), e, f.git.at, json!({}));
        } else if let Some(n) = sum.filter(|n| !f.git.busy && (n.left > 0 || n.local > 0)) {
            let what = if n.left > 0 {
                format!("{} changed files are not committed yet.", n.left)
            } else {
                "Committed on this computer, not pushed yet.".into()
            };
            add(
                "save",
                false,
                Some(f),
                &format!("Approved. {what}"),
                f.since,
                json!({}),
            );
        } else if sum.is_some_and(|n| n.pushed > 0) {
            let into = f.landed();
            let what = if into.is_empty() {
                format!(
                    "Pushed. Merge it on {}, then mark it as merged here.",
                    s.project.server_name()
                )
            } else {
                format!(
                    "Looks merged into {}. Mark it as merged here, so that tasks waiting for it can start.",
                    into.join(" and ")
                )
            };
            add(
                "merge",
                false,
                Some(f),
                &what,
                f.git.at.or(f.since),
                json!({"landed": !into.is_empty()}),
            );
        } else if f.status == "built" {
            add(
                "review",
                false,
                Some(f),
                "Built. Try it, then approve it or ask for changes.",
                f.since,
                json!({}),
            );
        }
        if let Some(x) = f
            .asks
            .iter()
            .rev()
            .find(|x| x.state != "working" && !x.seen)
            .filter(|_| f.status != "deleted")
        {
            add(
                "answer",
                false,
                Some(f),
                &x.q,
                Some(x.at),
                json!({"who": x.who, "ok": x.state == "done"}),
            );
        }
    }
    let key = |x: &Value| (x["now"] != true, x["since"].as_f64().unwrap_or(0.0));
    out.sort_by(|a, b| key(a).0.cmp(&key(b).0).then(key(a).1.total_cmp(&key(b).1)));
    out
}

/// The steps the program does itself, in the same form as agent runs, so that they can be compared.
pub fn program_runs(s: &State) -> Vec<Row> {
    let steps = s
        .features
        .values()
        .flat_map(|f| f.trail.iter().map(move |t| (f, t)))
        .filter(|(_, t)| PROGRAM.iter().any(|p| p.0 == t.step));
    steps
        .map(|(f, t)| Row {
            task: f.id.clone(),
            agent: "program".into(),
            role: "The program (no AI)".into(),
            step: t.step.clone(),
            model: String::new(),
            at: Some(t.at),
            ms: whole(1000.0 * t.spent()),
            wait: 0,
            slowest: None,
            cost: 0.0,
            ok: true,
            cmds: 0,
            tools: 0,
            helpers: 0,
            fails: count(t.bad.as_ref().map_or(0, Vec::len)),
            blocked: 0,
            repeats: 0,
            tok: Tokens::default(),
            tokens: 0,
            procs: if t.step == "setup" { 1 } else { 8 },
            memory: None,
            part: false,
            live: t.end.is_none(),
            back: false,
            away: false,
            hits: vec![],
            failed: vec![],
            ended: None,
        })
        .collect()
}

/// One task's screen: its path with time and tokens per step, crew, inputs, documents and history.
pub fn detail(f: &Feature, s: &State, logs: &Logs, runs: &[&Row]) -> Value {
    let at = ORDER.iter().position(|x| *x == place(f));
    let steps: Vec<Value> = ORDER
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let kinds: &[&str] = match *k {
                "brainstorm" => &["spec", "respec"],
                "plan" => &["plan", "replan", "decide"],
                "build" => &["build"],
                "checks" => &["fix"],
                "test" => &["test", "retest"],
                "setup" => &[],
                _ => &["review", "settle"],
            };
            let mine: Vec<&&Row> = runs.iter().filter(|x| kinds.contains(&x.step.as_str())).collect();
            let time = times::spent(f, k, 0.0);
            let mut state = if at.is_some_and(|a| i < a) || f.is(&["approved", "merged"]) { "done" } else if at == Some(i) { "now" } else { "next" };
            if state == "now" && f.waiting().is_some() {
                state = "you";
            }
            if f.skips.iter().any(|x| x == k) {
                state = "skipped";
            }
            if f.mark(k).is_some() {
                state = "done";
            } else if *k == "setup" && state == "done" && f.env.is_none() {
                state = "next";
            }
            json!({"id": k, "state": state, "ms": whole(1000.0 * time), "tokens": mine.iter().map(|x| x.tokens).sum::<i64>(), "cost": mine.iter().map(|x| x.cost).sum::<f64>(),
                "fails": mine.iter().map(|x| x.fails).sum::<i64>(), "agents": mine.iter().map(|x| &x.agent).collect::<BTreeSet<_>>()})
        })
        .collect();
    let gate = f
        .waiting()
        .map(|g| merged(json!(g), json!({"sum": summary(&s.project, f, &g.step)})));
    let askable: Vec<Value> = f
        .agents
        .iter()
        .filter(|(_, a)| a.session.is_some())
        .map(|(n, _)| json!({"name": n, "title": title(&s.project, n), "memory": memory(runs, n)}))
        .collect();
    let mut land = json!(f.land);
    if let Some(x) = land.as_object_mut() {
        x.remove("print");
        x.remove("program");
    }
    let usual = times::usual(f, s).map(|u| {
        u.into_iter()
            .map(|(step, secs)| (step, whole(1000.0 * secs)))
            .collect::<IndexMap<_, _>>()
    });
    json!({"id": f.id, "land": land, "usual": usual, "eta": times::eta(f, s).map(whole), "steps": steps, "agents": agents(f, s, logs), "inputs": f.inputs, "gate": gate, "docs": documents(f), "runs": runs, "about": about(f), "asks": f.asks, "askable": askable,
        "decisions": f.decisions, "feedback": f.feedback, "next_round": f.next_round, "memo": f.memo, "asked": s.questions.iter().filter(|q| q.feature == f.id).collect::<Vec<_>>(),
        "events": f.events, "tips": []})
}

/// How many tokens an agent carries with it. Asking it a question means reading them all again.
fn memory(runs: &[&Row], agent: &str) -> i64 {
    runs.iter()
        .rev()
        .filter(|x| x.agent == agent)
        .find_map(|x| x.memory.filter(|m| *m > 0))
        .unwrap_or(0)
}

/// The task's documents that are worth opening, as `file` and `name`, in the order the page lists them.
/// The task's page, the reader and the search all list these.
pub fn documents(f: &Feature) -> Vec<Value> {
    let work = f.work();
    let mut docs: Vec<Value> = DOCS
        .iter()
        .filter(|(n, _)| work.join(n).metadata().is_ok_and(|m| m.len() > 60))
        .map(|(n, t)| json!({"file": n, "name": t}))
        .collect();
    let mut lanes: Vec<String> = std::fs::read_dir(work.join("lanes"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|x| {
            x.file_name()
                .to_str()?
                .strip_suffix(".md")
                .map(String::from)
        })
        .collect();
    lanes.sort();
    docs.extend(
        lanes
            .iter()
            .map(|n| json!({"file": format!("lanes/{n}.md"), "name": format!("What {n} did")})),
    );
    docs
}

/// One of the task's documents. Never a file from anywhere else.
pub fn document(f: &Feature, name: &str) -> String {
    let read = || {
        let work = f.work().canonicalize().ok()?;
        let p = work.join(name).canonicalize().ok()?;
        let ok = p.extension().is_some_and(|x| x == "md") && p.starts_with(&work);
        ok.then(|| std::fs::read(&p).ok())
            .flatten()
            .map(|raw| head(&String::from_utf8_lossy(&raw), 200_000).to_string())
    };
    read().unwrap_or_else(|| "Not found.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builders_are_named_by_repo_lane_and_round() {
        let repo = |key: &str, id: &str, name: &str| crate::project::Repo {
            key: key.into(),
            id: id.into(),
            name: name.into(),
            ..Default::default()
        };
        let p = Project {
            repos: vec![
                repo("shop-api", "API", "Backend"),
                repo("shop-web", "WEB", "Frontend"),
            ],
            ..Project::default()
        };
        assert_eq!(
            (
                builder(&p, "API-1", "shop-api", 0),
                builder(&p, "WEB-2", "shop-web", 3),
                builder(&p, "login", "shop-api", 1)
            ),
            ("API-1".into(), "WEB-2-r3".into(), "API-login-r1".into())
        );
        assert_eq!(
            (
                title(&p, "tester-r2"),
                title(&p, "API-fix"),
                title(&p, "WEB-1-r1")
            ),
            (
                "tester".into(),
                "backend fixer".into(),
                "frontend builder 1-r1".into()
            )
        );
    }

    #[test]
    fn a_failed_save_comes_before_the_programs_own_pause() {
        let mut s = State::empty();
        s.paused = Some("Claude is signed out.".into());
        let e = std::io::Error::from(std::io::ErrorKind::StorageFull);
        s.unsaved = Some(crate::state::Unsaved::new("/x/state.json".into(), &e));
        let cards = needs(&s);
        assert_eq!(
            cards
                .iter()
                .map(|x| [&x["kind"], &x["file"], &x["fix"]])
                .collect::<Vec<_>>(),
            [
                [
                    &json!("unsaved"),
                    &json!("/x/state.json"),
                    &json!("Free some space on this disk.")
                ],
                [&json!("program"), &Value::Null, &Value::Null]
            ]
        );
    }

    #[test]
    fn going_on_from_the_spare_copy_is_told_without_holding_up_work() {
        for (file, was) in [
            (Some("/x/state.damaged.json"), "damaged"),
            (None, "missing"),
        ] {
            let mut s = State::empty();
            s.recovered = Some(crate::state::Recovered {
                copy: 5.0,
                file: file.map(String::from),
                at: 9.0,
            });
            let text = format!("The task list was {was}, so Midas went on from its spare copy.");
            assert_eq!(
                needs(&s),
                [
                    json!({"kind": "spare", "now": false, "feature": null, "title": "", "text": text,
                    "since": 9.0, "copy": 5.0, "file": file})
                ]
            );
        }
    }

    #[test]
    fn documents_stay_inside_the_task() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("w")).unwrap();
        for (p, t) in [("w/a.md", "A"), ("secret.md", "S"), ("w/b.txt", "B")] {
            std::fs::write(d.path().join(p), t).unwrap();
        }
        let mut f = Feature::new("A", "t", "", "", &[]);
        f.work = Some(d.path().join("w").to_string_lossy().into());
        assert_eq!(
            ["a.md", "../secret.md", "b.txt", "none.md"].map(|n| document(&f, n)),
            ["A", "Not found.", "Not found.", "Not found."].map(String::from)
        );
    }

    #[test]
    fn documents_are_listed_in_order() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("lanes")).unwrap();
        let long = "x".repeat(61);
        for (p, t) in [
            ("plan.md", long.as_str()),
            ("brief.md", &long),
            ("decisions.md", "#"),
            ("lanes/B-1.md", "B"),
            ("lanes/A-1.md", "A"),
            ("lanes/x.txt", "x"),
        ] {
            std::fs::write(d.path().join(p), t).unwrap();
        }
        let mut f = Feature::new("A", "t", "", "", &[]);
        f.work = Some(d.path().to_string_lossy().into());
        assert_eq!(
            documents(&f),
            [
                json!({"file": "brief.md", "name": "Brief"}),
                json!({"file": "plan.md", "name": "Plan"}),
                json!({"file": "lanes/A-1.md", "name": "What A-1 did"}),
                json!({"file": "lanes/B-1.md", "name": "What B-1 did"}),
            ]
        );
        f.work = None;
        assert!(
            documents(&f).is_empty(),
            "a task without a work folder has documents"
        );
    }
}
