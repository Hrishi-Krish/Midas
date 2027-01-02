//! What Midas remembers between runs: state.json. Fields this version does not know are kept.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::away::Away;
use crate::config::Config;
use crate::project::Project;
use crate::re;
use crate::skills::{Kind, Place};
use crate::util::{now, parse_clock};

pub type Texts = IndexMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub features: IndexMap<String, Feature>,
    pub order: Vec<String>,
    pub questions: Vec<Question>,
    pub paused: Option<String>,
    pub events: Vec<String>,
    /// What already failed on development, by the commits it was checked at.
    pub baseline: IndexMap<String, IndexMap<String, Vec<String>>>,
    pub limit: Limit,
    /// Carry on with the backlog when the queue is empty.
    #[serde(default = "yes")]
    pub auto: bool,
    #[serde(default)]
    pub auto_mode: AutoMode,
    #[serde(default = "yes")]
    pub alerts: bool,
    /// The user was told that every task left waits for them, and no task was built since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stood_still: bool,
    /// The task the user's own services run from.
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage: Option<Feature>,
    /// The skill or plugin that Claude wrote and the user has not applied yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub craft: Option<Craft>,
    /// There until the user has read that Midas went on from the spare copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<Recovered>,
    /// The project these tasks belong to. Not kept here; its own file says what it is.
    #[serde(skip)]
    pub project: Arc<Project>,
    /// There while this file cannot be written.
    #[serde(skip)]
    pub unsaved: Option<Unsaved>,
    /// There while Claude cannot be reached. Not saved: after a restart Midas simply tries again.
    #[serde(skip)]
    pub away: Option<Away>,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

fn yes() -> bool {
    true
}

/// Midas went on from the spare copy, and the user has not read that yet.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Recovered {
    /// When the spare copy was made.
    pub copy: f64,
    /// Where the damaged file is now. None: `state.json` was missing.
    pub file: Option<String>,
    /// When Midas went on from it.
    pub at: f64,
}

/// Why the last save failed. Only in memory: it is about this run, not about the tasks.
#[derive(Clone, Debug)]
pub struct Unsaved {
    pub file: PathBuf,
    /// A full sentence, or the system's own words.
    pub reason: String,
    /// What the user can do about it.
    pub fix: &'static str,
    /// When saving was last tried.
    pub tried: Instant,
}

impl Unsaved {
    pub fn new(file: PathBuf, e: &std::io::Error) -> Unsaved {
        use std::io::ErrorKind as Kind;
        let (reason, fix) = match e.kind() {
            Kind::StorageFull | Kind::QuotaExceeded => {
                ("The disk is full.".into(), "Free some space on this disk.")
            }
            Kind::PermissionDenied | Kind::ReadOnlyFilesystem => (
                "The folder is read-only, or your user may not write in it.".into(),
                "Make the folder writable for your user.",
            ),
            Kind::NotFound => (
                "The folder is gone.".into(),
                "Put the folder back, or connect its disk again.",
            ),
            _ => (e.to_string(), "Check the folder and its disk."),
        };
        Unsaved {
            file,
            reason,
            fix,
            tried: Instant::now(),
        }
    }
}

/// A draft of a skill or plugin.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Craft {
    pub place: Place,
    pub kind: Kind,
    pub name: String,
    pub new: bool,
    /// working, done or failed
    pub state: String,
    pub wishes: Vec<Wish>,
    #[serde(default)]
    pub session: Option<String>,
    /// What the session cost so far.
    #[serde(default)]
    pub total: f64,
}

/// What the user asked for, and Claude's answer.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Wish {
    pub text: String,
    pub reply: String,
    pub error: String,
    pub cost: f64,
    pub at: f64,
}

impl Craft {
    pub fn new(place: Place, kind: Kind, name: String, new: bool) -> Craft {
        Craft {
            place,
            kind,
            name,
            new,
            state: String::new(),
            wishes: vec![],
            session: None,
            total: 0.0,
        }
    }
    pub fn working(&self) -> bool {
        self.state == "working"
    }
}

/// What Midas does by itself while the user is away. The backlog has a switch of its own, `State::auto`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a switch of its own on the settings page"
)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoMode {
    /// The main switch. The others count only while it is on.
    pub on: bool,
    /// Go on after the brainstorm without an OK, and take the recommended answer to questions.
    pub decide: bool,
    /// Make a task of what the usage page finds worth improving.
    pub findings: bool,
    /// Think of new tasks when nothing else is left.
    pub ideas: bool,
    /// How many tasks of its own may be there before the user has dealt with them.
    pub most: usize,
    /// The findings that have had their task.
    pub raised: Vec<String>,
}

impl Default for AutoMode {
    fn default() -> Self {
        AutoMode {
            on: false,
            decide: true,
            findings: true,
            ideas: true,
            most: 10,
            raised: vec![],
        }
    }
}

impl AutoMode {
    pub fn decides(&self) -> bool {
        self.on && self.decide
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Limit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<IndexMap<String, Option<f64>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_until: Option<f64>,
    /// Dollars a day may cost before building pauses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily: Option<f64>,
    /// The day on which the daily limit last paused building.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_hit: Option<String>,
}

impl Limit {
    pub fn until(&self) -> f64 {
        self.until.unwrap_or(0.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, saved by name in state.json"
)]
pub struct Feature {
    pub id: String,
    pub title: String,
    pub tier: String,
    pub line: String,
    pub slug: String,
    pub status: String,
    pub stage: String,
    pub depends_on: Vec<String>,
    pub note: String,
    pub round: usize,
    pub feedback: Vec<String>,
    /// The result file of every finished step, as the agent wrote it.
    pub steps: IndexMap<String, Value>,
    pub pending: IndexMap<String, Pending>,
    pub agents: IndexMap<String, Agent>,
    pub decisions: Vec<String>,
    pub app_spend: f64,
    pub spent: f64,
    pub test_spent: f64,
    pub work: Option<String>,
    pub env: Option<Env>,
    pub result: Option<Value>,
    pub queued: bool,
    pub seen: String,
    pub since: Option<f64>,
    /// Steps to wait after.
    pub stops: Vec<String>,
    /// Waits already OK'd.
    pub passed: Vec<String>,
    pub gate: Option<Gate>,
    /// What the user adds between steps.
    pub inputs: Vec<Input>,
    pub mail: IndexMap<String, Vec<String>>,
    pub skips: Vec<String>,
    pub trail: Vec<Trail>,
    /// What happened to it, oldest first, as in the project's own list.
    #[serde(default)]
    pub events: Vec<String>,
    pub asks: Vec<Ask>,
    pub git: Git,
    /// Steps the user did, by "round-step".
    pub marked: IndexMap<String, Mark>,
    /// Where the task stands since it was last moved by hand.
    pub from: Option<From>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_key: Option<String>,
    #[serde(default)]
    pub next_round: bool,
    /// Why it is being stopped right now: hold, delete or skip.
    #[serde(
        default,
        deserialize_with = "text_or_nothing",
        skip_serializing_if = "Option::is_none"
    )]
    pub skip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    /// It was in the queue when it was deleted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub was_queued: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub now: bool,
    /// The user's own notes. Unlike `note`, they must never be given to an agent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub memo: String,
    /// Midas added it by itself, out of its "findings" or its "ideas".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<String>,
    /// Review and merge for me: the choice, and how far it has come.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land: Option<Land>,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

fn text_or_nothing<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Value::deserialize(d)?
        .as_str()
        .filter(|x| !x.is_empty())
        .map(String::from))
}
/// Tells "not there" from null.
fn there<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// The user's choice to have a built task reviewed and merged, and what has been done of it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Land {
    /// The user's choice.
    pub on: bool,
    /// The loop has it, or will.
    pub going: bool,
    /// "", start, review, commit, update, checks, push, merge, local, after or restart.
    pub step: String,
    /// Number of the present or last review: step `review-{n}`, agent `reviewer-{n}`.
    pub n: usize,
    /// Repo to the tree that was reviewed. It moves along with a merge from the target branch.
    pub print: Texts,
    /// Repo to the files in which an agent settled a conflict with the target branch.
    pub settled: Texts,
    /// None until the reviewer has answered.
    pub review: Option<Review>,
    /// The target branch came in, and the checks have not passed since.
    pub check: bool,
    /// Repo to the commit on the target branch that holds the work.
    pub merged: Texts,
    /// Commands after the merge that finished.
    pub ran: usize,
    /// The stamp of the Midas program before the first of those commands.
    pub program: String,
    /// The user's services to start again: those that ran when this got there.
    pub services: Vec<String>,
    /// Sentences about what happened after the merge.
    pub notes: Vec<String>,
    /// Why it stopped.
    pub stop: Option<Stop>,
}

impl Land {
    /// Forget all progress. The choice and the number of the last review stay.
    pub fn again(&mut self) {
        *self = Land {
            on: self.on,
            n: self.n,
            ..Land::default()
        };
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Review {
    pub summary: String,
    /// What must be fixed before a merge.
    pub must: Vec<Point>,
    pub remarks: Vec<Point>,
    pub cost: f64,
    pub at: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Point {
    /// Such as `repo/src/x.rs:12`, or "".
    pub at: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Stop {
    pub step: String,
    pub text: String,
    pub at: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Env {
    pub ws: String,
    pub branch: String,
    /// What each repo's branch began from, such as `origin/main`.
    #[serde(default)]
    pub from: Texts,
    /// Where each repo stands now, and where the task began. They move apart once something is committed.
    #[serde(default)]
    pub bases: Texts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<Texts>,
}

impl Env {
    pub fn repo(&self, repo: &str) -> PathBuf {
        PathBuf::from(&self.ws).join(repo)
    }
    pub fn start(&self, repo: &str) -> String {
        self.start
            .as_ref()
            .unwrap_or(&self.bases)
            .get(repo)
            .cloned()
            .unwrap_or_default()
    }
    /// The branch this work is meant for.
    pub fn target(&self, repo: &str) -> &str {
        self.from.get(repo).map_or("origin/HEAD", |x| x)
    }
    pub fn exists(&self) -> bool {
        PathBuf::from(&self.ws).exists()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    pub msg: String,
    pub sent: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agent {
    pub model: String,
    pub session: Option<String>,
    pub new_session: String,
    pub cost: f64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Gate {
    pub key: String,
    pub step: String,
    pub since: f64,
    pub answer: Option<String>,
    pub text: String,
    pub n: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Input {
    pub id: String,
    pub before: String,
    pub text: String,
    pub at: f64,
    pub to: Vec<String>,
    pub round: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trail {
    pub step: String,
    pub text: String,
    pub at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    /// Time spent held up is not the step's own time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_to: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bad: Option<Vec<String>>,
}

impl Trail {
    /// Seconds the stage took so far, without the time it was held up.
    pub fn spent(&self) -> f64 {
        (self.end.unwrap_or_else(now) - self.at - self.held.unwrap_or(0.0)).max(0.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ask {
    pub id: String,
    pub agent: String,
    pub who: String,
    pub q: String,
    pub a: String,
    pub at: f64,
    pub round: usize,
    pub src: Option<String>,
    pub session: Option<String>,
    pub state: String,
    pub error: String,
    pub cost: f64,
    pub total: f64,
    pub ms: i64,
    pub seen: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Git {
    pub busy: bool,
    pub error: Texts,
    pub links: Texts,
    /// Commits made from the page.
    pub mine: Vec<String>,
    /// Texts of undone ones.
    pub msg: Texts,
    pub draft: Option<Draft>,
    pub sum: Option<Tally>,
    pub at: Option<f64>,
    /// What a push is doing beyond pushing, such as settling a conflict.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doing: String,
    /// Since when a conflict is being settled. None: none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<f64>,
    /// The last thing the agent that settles it said or did.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last: String,
    /// A conflict could not be settled the last time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clash: bool,
    /// What the user told the agent about it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub advice: String,
    /// A merge that is not checked yet, and where the branch goes back to if the program ends now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back: Option<Move>,
}

impl Git {
    /// Nothing is being settled any more.
    pub fn settled(&mut self) {
        self.doing.clear();
        self.last.clear();
        (self.since, self.back) = (None, None);
    }
}

/// A task's branch in `repo` that goes from one commit to another.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Move {
    pub repo: String,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Draft {
    pub state: String,
    pub text: Texts,
    pub error: String,
    pub cost: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tally {
    pub left: usize,
    pub local: usize,
    pub pushed: usize,
    #[serde(default)]
    pub links: Texts,
    /// The target branches that hold all of the task's commits. Empty: it does not look merged.
    #[serde(default)]
    pub landed: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Mark {
    pub at: f64,
    pub text: String,
    pub passed: bool,
    /// The step's result before it was marked, if marking changed it.
    #[serde(
        default,
        deserialize_with = "there",
        skip_serializing_if = "Option::is_none"
    )]
    pub old: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Before>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Before {
    pub was: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct From {
    pub step: String,
    pub at: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub feature: String,
    pub agent: String,
    pub question: String,
    pub why: String,
    pub options: Vec<Value>,
    pub recommended: String,
    pub on_timeout: String,
    pub deadline: f64,
    pub answer: Option<String>,
    pub state: String,
}

impl Question {
    /// Whether the agent may go on with its own recommendation if nobody answers.
    pub fn can_guess(&self) -> bool {
        self.on_timeout != "skip" && !self.recommended.is_empty()
    }
}

impl Feature {
    pub fn new(id: &str, title: &str, tier: &str, line: &str, stops: &[String]) -> Feature {
        Feature {
            id: id.into(),
            title: title.into(),
            tier: tier.into(),
            line: line.into(),
            slug: slugify(id, title),
            status: "ready".into(),
            seen: "ready".into(),
            since: Some(now()),
            stops: stops.to_vec(),
            stage: String::new(),
            depends_on: vec![],
            note: String::new(),
            round: 0,
            feedback: vec![],
            steps: IndexMap::new(),
            pending: IndexMap::new(),
            agents: IndexMap::new(),
            decisions: vec![],
            app_spend: 0.0,
            spent: 0.0,
            test_spent: 0.0,
            work: None,
            env: None,
            result: None,
            queued: false,
            passed: vec![],
            gate: None,
            inputs: vec![],
            mail: IndexMap::new(),
            skips: vec![],
            trail: vec![],
            events: vec![],
            asks: vec![],
            git: Git::default(),
            marked: IndexMap::new(),
            from: None,
            base: None,
            baseline_key: None,
            next_round: false,
            skip: None,
            was: None,
            was_queued: false,
            before: None,
            now: false,
            memo: String::new(),
            made: None,
            land: None,
            other: Map::new(),
        }
    }
    /// Whether the loop is reviewing and merging it, or will.
    pub fn landing(&self) -> bool {
        self.land.as_ref().is_some_and(|x| x.going) && self.status != "deleted"
    }
    pub fn is(&self, statuses: &[&str]) -> bool {
        statuses.contains(&self.status.as_str())
    }
    /// The wait that has no answer yet.
    pub fn waiting(&self) -> Option<&Gate> {
        self.gate.as_ref().filter(|g| g.answer.is_none())
    }
    /// The branches an approved task looks merged into. Empty while it is being pushed.
    pub fn landed(&self) -> &[String] {
        match &self.git.sum {
            Some(n) if self.status == "approved" && !self.git.busy => &n.landed,
            _ => &[],
        }
    }
    pub fn here(&self) -> bool {
        self.env.as_ref().is_some_and(Env::exists)
    }
    /// Whether its folder should hold the copied dependencies. They are removed after a merge.
    pub fn keeps_copies(&self) -> bool {
        !self.is(&["merged", "deleted"])
    }
    pub fn work(&self) -> PathBuf {
        PathBuf::from(
            self.work
                .as_deref()
                .filter(|x| !x.is_empty())
                .unwrap_or("/nonexistent"),
        )
    }
    pub fn mark(&self, step: &str) -> Option<&Mark> {
        self.marked.get(&format!("{}-{step}", self.round))
    }
    pub fn plan(&self, round: usize) -> Option<&Value> {
        self.steps.get(&format!("plan-{round}"))
    }
    /// All it has cost so far.
    pub fn cost(&self) -> f64 {
        self.agents.values().map(|a| a.cost).sum::<f64>() + self.app_spend + self.spent
    }
    /// What its present testers have cost.
    pub fn tester_cost(&self) -> f64 {
        self.agents
            .iter()
            .filter(|(n, _)| n.starts_with("tester"))
            .map(|(_, a)| a.cost)
            .sum()
    }
}

impl State {
    pub fn empty() -> State {
        State {
            features: IndexMap::new(),
            order: vec![],
            questions: vec![],
            paused: None,
            events: vec![],
            baseline: IndexMap::new(),
            limit: Limit::default(),
            auto: true,
            auto_mode: AutoMode::default(),
            alerts: true,
            stood_still: false,
            active: None,
            triage: None,
            craft: None,
            recovered: None,
            project: Arc::default(),
            unsaved: None,
            away: None,
            other: Map::new(),
        }
    }

    pub fn read(raw: &str, cfg: &Config) -> Result<State, String> {
        let mut v: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        check_shape(&v)?;
        bring_up_to_date(&mut v, cfg);
        serde_json::from_value(v).map_err(|e| e.to_string())
    }
}

/// What `bring_up_to_date` relies on: it would end the program on anything else.
fn check_shape(v: &Value) -> Result<(), String> {
    let Some(features) = v.get("features").and_then(Value::as_object) else {
        return Err("it is not a task list".into());
    };
    // Every version has written these for each task.
    let needed = ["id", "status", "steps", "round", "pending"];
    let whole = |f: &Value| needed.iter().all(|k| f.get(k).is_some());
    match features.iter().find(|(_, f)| !whole(f)) {
        Some((key, _)) => Err(format!("the task {key} is incomplete")),
        None => Ok(()),
    }
}

/// "MV2-001", "Reports: monthly (new)" gives "mv2-001-reports".
pub fn slugify(id: &str, title: &str) -> String {
    let title = re!(r"\(.*?\)")
        .replace_all(title.split(':').next().unwrap_or(""), "")
        .to_lowercase();
    let title = re!(r"[^a-z0-9]+").replace_all(&title, "-").into_owned();
    let words: Vec<&str> = title.trim_matches('-').split('-').take(5).collect();
    format!("{}-{}", id.to_lowercase(), words.join("-"))
        .trim_matches('-')
        .to_string()
}

/// The task an event is about: the text up to the first colon or space. Not always a task.
pub fn event_task(text: &str) -> &str {
    text.split([':', ' ']).next().unwrap_or("")
}

/// Lists of events keep their newest 200.
pub fn keep_newest(events: &mut Vec<String>) {
    let extra = events.len().saturating_sub(200);
    events.drain(..extra);
}

/// Which step a stage belongs to.
pub fn stage_step(text: &str) -> &'static str {
    let steps: [(&regex::Regex, &str); 13] = [
        (re!(r"^(setting up|copying its dependencies)"), "setup"),
        (re!(r"^waiting for your OK"), "you"),
        (re!(r"^(re)?(working the )?brainstorm"), "brainstorm"),
        (re!(r"^(changing the )?plan"), "plan"),
        (re!(r"^checking the untouched"), "baseline"),
        (re!(r"^(building|adding your input)"), "build"),
        (re!(r"^(testing|fixing \d+ failed test)"), "test"),
        (re!(r"^running lint"), "checks"),
        (re!(r"^fixing"), "fix"),
        (re!(r"^ordering"), "triage"),
        (re!(r"^thinking of"), "ideas"),
        (re!(r"^reviewing the changes"), "review"),
        (
            re!(
                r"^(getting ready to review|committing the changes|bringing in the latest|settling the conflict|pushing its branch|merging into|updating your own|running the project's commands|restarting your services)"
            ),
            "land",
        ),
    ];
    steps
        .iter()
        .find(|(r, _)| r.is_match(text))
        .map_or("other", |x| x.1)
}

/// State written by an earlier version gets the fields it lacks.
fn bring_up_to_date(s: &mut Value, cfg: &Config) {
    let extra = json!({"stops": cfg.stops, "passed": [], "gate": null, "inputs": [], "mail": {}, "skips": [], "trail": [], "asks": [], "marked": {}, "from": null,
        "git": {"busy": false, "error": {}, "links": {}, "mine": [], "msg": {}, "draft": null, "sum": null, "at": null}});
    let Value::Object(extra) = &extra else {
        unreachable!("an object is written above, not {extra}")
    };
    let events: Vec<String> = s["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    if let Some(all) = s["features"].as_object_mut() {
        for f in all.values_mut().filter_map(Value::as_object_mut) {
            if !f.contains_key("queued") {
                let mark = format!("  {}", f["id"].as_str().unwrap_or(""));
                let last = events
                    .iter()
                    .rev()
                    .find(|e| e.contains(&mark))
                    .and_then(|e| parse_clock(e.get(..16)?));
                f.insert("queued".into(), json!(false));
                f.insert("seen".into(), f["status"].clone());
                f.insert("since".into(), json!(last));
            }
            if !f.contains_key("stops") {
                upgrade(f, extra, &events);
            }
            fill_in(f, extra);
            // Not in `extra`: an older file's history comes from the project's list.
            if !f.contains_key("events") {
                let id = f.get("id").and_then(Value::as_str);
                let mut own: Vec<String> = events
                    .iter()
                    .filter(|e| e.get(18..).is_some_and(|x| Some(event_task(x)) == id))
                    .cloned()
                    .collect();
                keep_newest(&mut own);
                f.insert("events".into(), json!(own));
            }
            if let Some(env) = f.get_mut("env").and_then(Value::as_object_mut)
                && !env.contains_key("start")
            {
                env.insert(
                    "start".into(),
                    env.get("bases").cloned().unwrap_or_default(),
                );
            }
            // An earlier version opened merge requests itself.
            if let Some(mr) = f.remove("mr").filter(|x| !x.is_null())
                && let Some(git) = f.get_mut("git").and_then(Value::as_object_mut)
            {
                let open = mr["repos"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(_, x)| {
                        x["open"] == true && x["url"].as_str().is_some_and(|u| !u.is_empty())
                    });
                let links = open.map(|(r, x)| (r.clone(), x["url"].clone()));
                git.insert("links".into(), Value::Object(links.collect()));
            }
        }
    }
    if let Some(t) = s.get_mut("triage").and_then(Value::as_object_mut) {
        t.remove("mr");
        fill_in(t, extra);
        for (k, v) in [
            ("queued", json!(false)),
            ("seen", json!("ready")),
            ("since", Value::Null),
        ] {
            t.entry(k).or_insert(v);
        }
    }
}

fn fill_in(f: &mut Map<String, Value>, extra: &Map<String, Value>) {
    for (k, v) in extra {
        f.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

/// Give a task from an earlier version the new fields, without asking about work it has already moved past.
fn upgrade(f: &mut Map<String, Value>, extra: &Map<String, Value>, events: &[String]) {
    f.extend(extra.clone());
    if f["steps"].get("spec").is_some()
        && (f["round"] != 0
            || f["steps"].get("plan-0").is_some()
            || f["pending"].get("plan-0").is_some())
    {
        f["passed"] = json!(["0-brainstorm"]);
    }
    if f["status"] == "approved" && f.get("merged").is_some_and(|x| x == true) {
        f["status"] = json!("merged"); // approving used to come after merging
        f["seen"] = json!("merged");
    }
    let id = f["id"].as_str().unwrap_or("").to_string();
    let rows: Vec<(f64, &str)> = events
        .iter()
        .filter_map(|e| Some((parse_clock(e.get(..16)?)?, e.get(18..)?)))
        .collect();
    let mut trail = vec![];
    for (i, (at, text)) in rows.iter().enumerate() {
        // how long past steps took, to the minute
        let Some(stage) = text.strip_prefix(&format!("{id}: ")) else {
            continue;
        };
        let step = stage_step(stage);
        let end = rows[i + 1..]
            .iter()
            .find(|(_, x)| {
                [id.as_str(), "Program", "Building stopped", "Stopped"]
                    .iter()
                    .any(|p| x.starts_with(p))
            })
            .map_or(*at, |x| x.0);
        if step != "other" && end > *at {
            trail.push(json!({"step": step, "text": stage, "at": at, "end": end}));
        }
    }
    f["trail"] = json!(trail);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_branches() {
        assert_eq!(slugify("MV2-001", "One thing: more"), "mv2-001-one-thing");
        assert_eq!(
            slugify("ADD-002", "A (big) list, of many small new words"),
            "add-002-a-list-of-many-small"
        );
    }

    #[test]
    fn a_failed_save_is_told_in_plain_words() {
        use std::io::{Error, ErrorKind as Kind};
        let told = |e: Error| {
            let u = Unsaved::new("state.json".into(), &e);
            (u.reason, u.fix)
        };
        for (kinds, reason, fix) in [
            (
                &[Kind::StorageFull, Kind::QuotaExceeded][..],
                "The disk is full.",
                "Free some space on this disk.",
            ),
            (
                &[Kind::PermissionDenied, Kind::ReadOnlyFilesystem][..],
                "The folder is read-only, or your user may not write in it.",
                "Make the folder writable for your user.",
            ),
            (
                &[Kind::NotFound][..],
                "The folder is gone.",
                "Put the folder back, or connect its disk again.",
            ),
        ] {
            for &kind in kinds {
                assert_eq!(told(kind.into()), (reason.into(), fix), "{kind:?}");
            }
        }
        assert_eq!(
            told(Error::other("odd")),
            ("odd".into(), "Check the folder and its disk.")
        );
    }

    #[test]
    fn content_that_is_no_task_list_is_an_error() {
        let cfg: Config = serde_json::from_str(crate::config::SETTINGS).unwrap();
        for raw in [
            "[]",
            "5",
            "null",
            r#""x""#,
            "{}",
            r#"{"features": []}"#,
            r#"{"features": {"A": 1}}"#,
            r#"{"features": {"A": {}}}"#,
            r#"{"features": {"A": {"id": "A", "status": "built", "steps": {}, "round": 0,
                "pending": {}, "git": 1, "mr": {"repos": {}}}}}"#,
        ] {
            assert!(State::read(raw, &cfg).is_err(), "{raw}");
        }
    }

    #[test]
    fn an_empty_list_has_nothing_to_tell_about_a_spare_copy() {
        let cfg: Config = serde_json::from_str(crate::config::SETTINGS).unwrap();
        let raw = serde_json::to_string(&State::empty()).unwrap();
        assert!(!raw.contains("recovered"), "{raw}");
        assert!(State::read(&raw, &cfg).unwrap().recovered.is_none());
    }

    #[test]
    fn a_failed_save_is_not_written_to_the_file() {
        let mut s = State::empty();
        let e = std::io::Error::other("odd");
        s.unsaved = Some(Unsaved::new("state.json".into(), &e));
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v.get("unsaved"), None, "{v}");
    }

    #[test]
    fn the_wait_for_claude_is_not_written_to_the_file() {
        let mut s = State::empty();
        s.away = Some(Away::default());
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v.get("away"), None, "{v}");
    }

    #[test]
    fn events_belong_to_tasks() {
        for (text, task) in [
            ("SHOP-1: text", "SHOP-1"),
            ("SHOP-12 Title: built", "SHOP-12"),
            ("Paused: SHOP-1 is stuck", "Paused"),
            ("", ""),
        ] {
            assert_eq!(event_task(text), task, "{text}");
        }
    }

    #[test]
    fn a_limit_without_the_daily_fields_loads_and_stays_without_them() {
        let limit: Limit = serde_json::from_str("{}").unwrap();
        assert_eq!(serde_json::to_string(&limit).unwrap(), "{}");
    }

    #[test]
    fn a_task_from_before_has_no_choice_to_merge_and_none_is_written() {
        let f = Feature::new("A-1", "t", "Must have", "line", &[]);
        let text = serde_json::to_string(&f).unwrap();
        assert!(!text.contains("\"land\""), "{text}");
        let back: Feature = serde_json::from_str(&text).unwrap();
        assert!(back.land.is_none() && !back.landing());
    }

    #[test]
    fn progress_with_fields_missing_loads_and_can_be_forgotten() {
        let mut land: Land =
            serde_json::from_str(r#"{"on": true, "going": true, "n": 2, "check": true}"#).unwrap();
        assert!(land.review.is_none() && land.merged.is_empty());
        let mut f = Feature::new("A-1", "t", "Must have", "line", &[]);
        f.land = Some(land.clone());
        assert!(f.landing());
        f.status = "deleted".into();
        assert!(!f.landing());
        land.again();
        assert_eq!(
            (land.on, land.going, land.n, land.check),
            (true, false, 2, false)
        );
    }

    #[test]
    fn stages_belong_to_steps() {
        for (text, step) in [
            ("copying its dependencies back", "setup"),
            ("brainstorm (Opus)", "brainstorm"),
            ("reworking the brainstorm (Opus)", "brainstorm"),
            ("changing the plan (Opus)", "plan"),
            ("fixing 2 failed test case(s)", "test"),
            ("fixing: backend: ruff", "fix"),
            ("adding your input: BE-1", "build"),
            ("built. Ready for your review.", "other"),
            ("waiting for your OK after the plan", "you"),
            ("getting ready to review and merge", "land"),
            ("reviewing the changes (Opus)", "review"),
            ("committing the changes", "land"),
            ("bringing in the latest dev", "land"),
            ("settling the conflict with the latest dev (Opus)", "land"),
            (
                "running lint, tests and builds again, with the latest dev (no AI)",
                "checks",
            ),
            ("pushing its branch", "land"),
            ("merging into dev and main", "land"),
            ("updating your own dev", "land"),
            ("running the project's commands after the merge", "land"),
            ("restarting your services", "land"),
        ] {
            assert_eq!(stage_step(text), step, "{text}");
        }
    }
}
