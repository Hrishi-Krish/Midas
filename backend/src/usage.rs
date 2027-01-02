//! Where the agents' tokens, time and commands went. Read from the logs they leave behind, so finished tasks count too.
//! Claude reports running totals per session, so each run is the difference from the run before it in the same session.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::ended::Ended;
use crate::guard;
use crate::project::Project;
use crate::re;
use crate::util::{count, field, head, list, local, now, number, round, tail, text, truthy, whole};

pub const STEP: [(&str, &str); 16] = [
    ("triage", "Order the queue"),
    ("ideas", "Think of new tasks"),
    ("spec", "Brainstorm"),
    ("respec", "Redo the brainstorm"),
    ("plan", "Plan"),
    ("replan", "Redo the plan"),
    ("decide", "Settle builders' questions"),
    ("build", "Build"),
    ("fix", "Fix problems"),
    ("test", "Test"),
    ("retest", "Test again"),
    ("explain", "Explain to you"),
    ("draft", "Draft commit messages"),
    ("skill", "Write skills"),
    ("review", "Review"),
    ("settle", "Settle conflicts"),
];
/// For a cut-off run whose log does not say why it ended.
const NO_REASON: (&str, &str) = (
    "reason not recorded",
    "Where no reason is recorded, the log is from an older version, or Midas was killed or the computer went off.",
);
/// Work that went backwards.
const BACK: [&str; 5] = ["respec", "replan", "decide", "fix", "retest"];
const ROLE: [(&str, &str); 10] = [
    ("triage", "Queue planner"),
    ("ideas", "Idea finder"),
    ("brainstorm", "Brainstormer"),
    ("planner", "Planner"),
    ("tester", "Tester"),
    ("explain", "Explainer"),
    ("draft", "Commit drafter"),
    ("writer", "Skill writer"),
    ("reviewer", "Reviewer"),
    ("settler", "Conflict settler"),
];

fn step_name(id: &str) -> &str {
    STEP.iter().find(|x| x.0 == id).map_or(id, |x| x.1)
}

pub fn role(p: &Project, agent: &str) -> String {
    if let Some(r) = p.of_agent(agent) {
        return format!("{} builder", r.name);
    }
    let kind = agent.split('-').next().unwrap_or(agent);
    ROLE.iter()
        .find(|x| x.0 == kind)
        .map_or(agent, |x| x.1)
        .into()
}

/// What a tool was asked to do, on one short line.
fn example(input: &Value) -> String {
    let all = crate::util::first(input, &["command", "file_path", "notebook_path"]);
    let one = join(all.split_whitespace(), " ");
    let mut cut: String = one.chars().take(80).collect();
    if cut.len() < one.len() {
        cut.push('…');
    }
    cut
}

/// What kind of failure a call's error text tells of.
fn failure(said: &str) -> &'static str {
    // Only the ends: a long output that merely mentions such words is not mistaken.
    let ends = format!("{}\n{}", head(said, 500), tail(said, 500));
    [
        (
            re!(r"(?i)\bcd:.*no such file or directory|cannot change to '"),
            "a folder that is not there",
        ),
        (
            re!(r"(?i)no matches found"),
            "a file pattern without a match",
        ),
        (
            re!(r"(?i)exceeds maximum allowed (size|tokens)"),
            "a file too large to read whole",
        ),
        (
            re!(r"(?i)no such file or directory|file does not exist"),
            "a file that is not there",
        ),
        (re!(r"(?i)command not found"), "a program that is not there"),
        (re!(r"(?i)timed out after"), "a command that took too long"),
        (
            re!(r"(?i)string to replace not found|has not been read yet|has been modified since"),
            "an edit that did not fit the file",
        ),
        (
            re!(r"(?i)permission to use .* denied|requires approval"),
            "a call that was not permitted",
        ),
        (
            re!(r"(?i)cancelled: parallel tool call|sibling tool call errored"),
            "a call given up because one beside it failed",
        ),
    ]
    .into_iter()
    .find(|(pattern, _)| pattern.is_match(&ends))
    .map_or("other", |x| x.1)
}

/// Each kind with its count and one example, most frequent first.
fn kinds<'a>(all: impl Iterator<Item = &'a (&'static str, String)>) -> String {
    let mut kinds: IndexMap<&str, (i64, &str)> = IndexMap::new();
    for (kind, asked) in all {
        let e = kinds.entry(kind).or_default();
        e.0 += 1;
        if e.1.is_empty() {
            e.1 = asked;
        }
    }
    kinds.sort_by(|_, a, _, b| b.0.cmp(&a.0));
    join(
        kinds.iter().map(|(kind, (n, asked))| {
            if asked.is_empty() {
                format!("{n} × {kind}")
            } else {
                format!("{n} × {kind}, such as \"{asked}\"")
            }
        }),
        "; ",
    )
}

fn step_of(key: &str) -> String {
    let mut parts = key.split('-');
    let (kind, rest) = (parts.next().unwrap_or(""), parts.collect::<Vec<_>>());
    match kind {
        "spec" if !rest.is_empty() => "respec",
        "plan" if rest.len() > 1 => "replan",
        "test" if rest.last() != Some(&"0") => "retest",
        _ => kind,
    }
    .into()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Tokens {
    pub fresh: i64,
    pub write: i64,
    pub read: i64,
    pub out: i64,
}

impl Tokens {
    fn each(&mut self, o: Tokens, f: impl Fn(i64, i64) -> i64) {
        *self = Tokens {
            fresh: f(self.fresh, o.fresh),
            write: f(self.write, o.write),
            read: f(self.read, o.read),
            out: f(self.out, o.out),
        };
    }
    pub fn add(&mut self, o: Tokens) {
        self.each(o, |a, b| a + b);
    }
    fn less(mut self, o: Tokens) -> Tokens {
        self.each(o, |a, b| (a - b).max(0));
        self
    }
    pub fn sum(&self) -> i64 {
        self.fresh + self.write + self.read + self.out
    }
}

/// One run of an agent, or one step of the program itself.
#[derive(Clone, Debug, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the page reads these fields by name"
)]
pub struct Row {
    pub task: String,
    pub agent: String,
    pub role: String,
    pub step: String,
    pub model: String,
    pub at: Option<f64>,
    pub wait: i64,
    /// The slowest command and its time. Only for the findings.
    #[serde(skip)]
    pub slowest: Option<(String, i64)>,
    pub cost: f64,
    pub ok: bool,
    pub cmds: i64,
    pub tools: i64,
    pub helpers: i64,
    pub fails: i64,
    pub blocked: i64,
    pub repeats: i64,
    pub ms: i64,
    pub tok: Tokens,
    pub tokens: i64,
    pub procs: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<i64>,
    pub part: bool,
    pub live: bool,
    pub back: bool,
    /// It could not reach Claude.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub away: bool,
    /// For the findings only: the rule and an example of each blocked try.
    #[serde(skip)]
    pub hits: Vec<(&'static str, String)>,
    /// For the findings only: the kind and an example of each failed call.
    #[serde(skip)]
    pub failed: Vec<(&'static str, String)>,
    /// For the findings only: why a run without a good result ended, if the log says.
    #[serde(skip)]
    pub ended: Option<Ended>,
}

/// What Claude reported for a session so far.
#[derive(Clone, Copy, Debug, Default)]
struct Totals {
    cost: f64,
    api: i64,
    helpers: i64,
    tok: Tokens,
}

impl Totals {
    fn from(v: &Value) -> Totals {
        let n = |k| whole(number(v, k));
        Totals {
            cost: number(v, "cost"),
            api: n("api"),
            helpers: n("helpers"),
            tok: Tokens {
                fresh: n("fresh"),
                write: n("write"),
                read: n("read"),
                out: n("out"),
            },
        }
    }
    fn json(&self) -> Value {
        json!({"cost": self.cost, "api": self.api, "helpers": self.helpers, "fresh": self.tok.fresh, "write": self.tok.write, "read": self.tok.read, "out": self.tok.out})
    }
}

#[derive(Default)]
struct Run {
    step: String,
    session: String,
    model: String,
    at: Option<f64>,
    end: Option<f64>,
    ms: i64,
    tok: Tokens,
    cost: f64,
    part: bool,
    ok: bool,
    cmds: i64,
    tools: i64,
    helpers: i64,
    fails: i64,
    blocked: i64,
    repeats: i64,
    /// Tool uses that wait for their result: id to the example of what they asked.
    asked: HashMap<String, String>,
    /// The rule and the example of each blocked try.
    hits: Vec<(&'static str, String)>,
    /// The kind and the example of each failed call that was not blocked.
    failed: Vec<(&'static str, String)>,
    ended: Option<Ended>,
    files: IndexMap<String, i64>,
    /// Files looked through with a search, which is the cheap way to read.
    searches: i64,
    /// Commands without a result yet: when they began, and what they were.
    running: IndexMap<String, (f64, String)>,
    /// Finished commands: from, to, and what they were.
    spans: Vec<(f64, f64, String)>,
    seen: HashSet<String>,
    /// Per message, as a message can be logged more than once.
    ids: IndexMap<String, Tokens>,
}

impl Run {
    fn known(&self) -> Tokens {
        let mut t = Tokens::default();
        self.ids.values().for_each(|x| t.add(*x));
        t
    }

    fn tool(&mut self, name: &str, i: &Value) {
        self.tools += 1;
        self.helpers += i64::from(["Agent", "Task"].contains(&name));
        let what = crate::util::first(i, &["command", "file_path"]);
        self.cmds += i64::from(name == "Bash");
        if name == "Grep" {
            self.searches += count(named(&field(i, "path")).len());
        }
        if !["Bash", "Read"].contains(&name) {
            return;
        }
        // Commands that are meant to be run again after a change, so repeating them is not waste.
        let again = re!(
            r"pytest|vitest|eslint|\btsc\b|ruff|alembic|\bnpm\b|\bnode\b|curl|git (diff|status)|psql|sleep|python|\bls\b|tail"
        );
        if !self
            .seen
            .insert(format!("{name}{what}{}", field(i, "offset")))
            && !again.is_match(&what)
        {
            self.repeats += 1;
        }
        let (mut opened, mut searched) = (IndexSet::new(), IndexSet::new());
        if name == "Read" {
            opened = named(&what);
        } else {
            // Each part of a command by itself. A `|` or `;` inside quotes does not split it.
            for part in re!(r#"(?:'[^']*'|"(?:\\.|[^"\\])*"|[^'"|;&\n])+"#).find_iter(&what) {
                let part = part.as_str();
                match re!(r"\b(cat|sed -n|head|less|awk|grep|rg)\b").find(part) {
                    Some(by) if ["grep", "rg"].contains(&by.as_str()) => {
                        searched.extend(named(part));
                    }
                    Some(_) => opened.extend(named(part)),
                    None => {}
                }
            }
        }
        self.searches += count(searched.difference(&opened).count());
        for p in opened {
            *self.files.entry(p).or_default() += 1;
        }
    }

    /// Time in which at least one command ran, and the slowest command, both in milliseconds.
    fn waited(&self) -> (i64, Option<(String, i64)>) {
        let end = self.end.unwrap_or(0.0);
        let mut all: Vec<(f64, f64, &str)> = self
            .spans
            .iter()
            .map(|(from, to, what)| (*from, *to, what.as_str()))
            .chain(
                self.running
                    .values()
                    .map(|(from, what)| (*from, end.max(*from), what.as_str())),
            )
            .collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut sum, mut until) = (0.0, f64::MIN);
        for (from, to, _) in &all {
            sum += (to - from.max(until)).max(0.0);
            until = until.max(*to);
        }
        let clip = |secs: f64| {
            let ms = whole(1000.0 * secs);
            if self.ms > 0 { ms.min(self.ms) } else { ms }
        };
        let slowest = all
            .iter()
            .max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))
            .map(|(from, to, what)| ((*what).to_string(), clip(to - from)));
        (clip(sum), slowest)
    }
}

/// The files a command or a tool call names, shortened to their place in the repo.
fn named(said: &str) -> IndexSet<String> {
    re!(r"[\w@./-]+\.(?:py|tsx?|jsx?|md|css|html|json|sql|ya?ml|toml)\b")
        .find_iter(said)
        .map(|p| {
            re!(r"^.*?/(?:features/[^/]+/[^/]+|work/[^/]+)/")
                .replace(p.as_str(), "")
                .into_owned()
        })
        .filter(|p| {
            !p.starts_with(['/', '.']) && p.contains('/')
                || ["plan.md", "brief.md", "decisions.md"].contains(&p.as_str())
        })
        .collect()
}

/// One agent's log file. Only what was added since the last look is read.
struct Log {
    path: PathBuf,
    agent: String,
    pos: u64,
    runs: Vec<Run>,
    /// The last run is still going on.
    open: bool,
    key: Option<String>,
    base: Option<Value>,
    /// Finished steps of the task, to tell a fix from an answered question.
    steps: Vec<String>,
    totals: IndexMap<String, Totals>,
}

impl Log {
    fn new(path: &Path) -> Log {
        let agent = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Log {
            path: path.into(),
            agent,
            pos: 0,
            runs: vec![],
            open: false,
            key: None,
            base: None,
            steps: vec![],
            totals: IndexMap::new(),
        }
    }

    fn update(&mut self) -> std::io::Result<bool> {
        let size = fs::metadata(&self.path)?.len();
        if size == self.pos {
            return Ok(false);
        }
        if size < self.pos {
            *self = Log {
                steps: std::mem::take(&mut self.steps),
                ..Log::new(&self.path)
            };
        }
        let mut file = fs::File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.pos))?;
        let mut data = vec![];
        file.read_to_end(&mut data)?;
        let end = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1); // the last line may still be being written
        self.pos += end as u64;
        for line in data[..end].split(|b| *b == b'\n') {
            if let Ok(d) = serde_json::from_slice::<Value>(line) {
                self.line(&d);
            }
        }
        Ok(end > 0)
    }

    /// The step of a run made before the program wrote it down: an agent's later runs are follow-ups.
    fn guess(&self) -> String {
        let kind = match self.agent.split('-').next().unwrap_or("") {
            "brainstorm" => "spec",
            "planner" => "plan",
            "tester" => "test",
            "triage" => "triage",
            _ => "build",
        };
        if let Some(last) = self.runs.last().filter(|r| !r.ok) {
            return last.step.clone(); // cut off, then carried on
        }
        match kind {
            _ if !self.runs.iter().any(|r| r.ok) => kind,
            "plan" => "decide",
            "build" if self.steps.iter().any(|k| k.starts_with("fix")) => "fix",
            "test" => "retest",
            _ => kind,
        }
        .into()
    }

    fn line(&mut self, d: &Value) {
        let kind = d["type"].as_str().unwrap_or("");
        if kind == "autobuild" {
            if let Some(step) = d["step"].as_str() {
                self.key = Some(step.into());
                self.base = d.get("base").filter(|x| truthy(Some(x))).cloned();
            } else if let Some(why) = d.get("ended")
                // Without an `init` since the last step, that run never began: the last one is older.
                && self.key.is_none()
                && let Some(r) = self.runs.last_mut().filter(|r| !r.ok)
            {
                r.ended = Ended::deserialize(why).ok();
                self.open = false;
            }
            return;
        }
        if kind == "system" && d["subtype"] == "init" {
            let Some(session) = d["session_id"].as_str() else {
                return;
            };
            let step = self
                .key
                .take()
                .map_or_else(|| self.guess(), |k| step_of(&k));
            self.runs.push(Run {
                step,
                session: session.into(),
                model: field(d, "model"),
                part: true,
                ..Run::default()
            });
            self.open = true;
            if let Some(base) = &self.base {
                self.totals
                    .entry(session.into())
                    .or_insert_with(|| Totals::from(base)); // a copy of a conversation starts with the totals of the original
            }
            return;
        }
        if !self.open {
            return;
        }
        let Some(r) = self.runs.last_mut() else {
            return;
        };
        let time = d["written_at"]
            .as_str()
            .or_else(|| d["timestamp"].as_str())
            .and_then(|x| chrono::DateTime::parse_from_rfc3339(x).ok())
            .map(|at| at.timestamp_micros() as f64 / 1e6);
        if let Some(at) = time {
            r.at.get_or_insert(at);
            r.end = Some(r.end.map_or(at, |end| end.max(at))); // lines can be slightly out of order
        }
        let content = list(&d["message"], "content");
        match kind {
            "assistant" => {
                let (message, usage) = (&d["message"], &d["message"]["usage"]);
                let n = |k| whole(number(usage, k));
                r.ids.insert(
                    text(&message["id"]),
                    Tokens {
                        fresh: n("input_tokens"),
                        write: n("cache_creation_input_tokens"),
                        read: n("cache_read_input_tokens"),
                        out: n("output_tokens"),
                    },
                );
                for c in content.iter().filter(|c| c["type"] == "tool_use") {
                    r.tool(&field(c, "name"), &c["input"]);
                    r.asked.insert(field(c, "id"), example(&c["input"]));
                    if c["name"] == "Bash"
                        && let Some(at) = time
                    {
                        // The same message can be logged twice: the first time counts.
                        r.running
                            .entry(field(c, "id"))
                            .or_insert_with(|| (at, field(&c["input"], "command")));
                    }
                }
            }
            "user" => {
                for c in content.iter().filter(|c| c["type"] == "tool_result") {
                    let id = field(c, "tool_use_id");
                    let asked = r.asked.remove(&id);
                    let done = r.running.shift_remove(&id);
                    if let (Some((from, what)), Some(to)) = (done, time) {
                        r.spans.push((from, to, what));
                    }
                    if !truthy(c.get("is_error")) {
                        continue;
                    }
                    let said = match &c["content"] {
                        Value::Array(all) => all
                            .iter()
                            .map(|x| field(x, "text"))
                            .collect::<Vec<_>>()
                            .join(" "),
                        other => text(other),
                    };
                    if said.contains("Blocked by autobuild") {
                        r.blocked += 1;
                        r.hits.push((guard::rule(&said), asked.unwrap_or_default()));
                    } else {
                        r.fails += 1;
                        r.failed.push((failure(&said), asked.unwrap_or_default()));
                    }
                }
            }
            "rate_limit_event" if d["rate_limit_info"]["status"] == "rejected" => {
                r.ended = Some(Ended::Limit);
            }
            "result" => self.result(d),
            _ => {}
        }
    }

    fn result(&mut self, d: &Value) {
        let Some((r, before)) = self.runs.split_last_mut() else {
            return;
        };
        let old = self.totals.get(&r.session).copied();
        let used = |k: &str| {
            d["modelUsage"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
                .map(|m| whole(number(m, k)))
                .sum()
        };
        let mut new = Totals {
            cost: number(d, "total_cost_usd"),
            api: whole(number(d, "duration_api_ms")),
            helpers: whole(number(&d["subagent_stats"], "spawned")),
            tok: Tokens {
                fresh: used("inputTokens"),
                write: used("cacheCreationInputTokens"),
                read: used("cacheReadInputTokens"),
                out: used("outputTokens"),
            },
        };
        if new.tok.sum() == 0
            && let Some(o) = old
        {
            new = Totals {
                cost: new.cost.max(o.cost),
                ..o
            }; // some failures come without totals
        }
        let old = old
            .filter(|o| new.cost >= o.cost - 1e-6)
            .unwrap_or_default(); // otherwise the session was counted afresh
        let mut tok = new.tok.less(old.tok);
        for x in before
            .iter_mut()
            .filter(|x| x.session == r.session && x.part)
        {
            tok = tok.less(x.known()); // a run that was cut off is inside this total; what it is known to have used stays with it
            x.part = false;
        }
        r.tok = tok;
        r.cost = (new.cost - old.cost).max(0.0);
        r.ms = whole(number(d, "duration_ms"));
        r.part = false;
        r.ok = !truthy(d.get("is_error"));
        let why = Ended::of(d);
        if r.ok {
            r.ended = None;
        } else if !(matches!(why, Some(Ended::Error | Ended::Unreachable))
            && r.ended == Some(Ended::Limit))
        {
            r.ended = why;
        }
        r.helpers = r.helpers.max(new.helpers - old.helpers);
        self.totals.insert(r.session.clone(), new);
        self.open = false;
    }

    fn rows(&self, project: &Project, task: &str) -> Vec<Row> {
        let last = self.runs.len().wrapping_sub(1);
        self.runs
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let tok = if r.tok.sum() > 0 { r.tok } else { r.known() };
                let (wait, slowest) = r.waited();
                Row {
                    task: task.into(),
                    agent: self.agent.clone(),
                    role: role(project, &self.agent),
                    step: r.step.clone(),
                    model: r.model.clone(),
                    at: r.at,
                    wait,
                    slowest,
                    cost: r.cost,
                    ok: r.ok,
                    cmds: r.cmds,
                    tools: r.tools,
                    helpers: r.helpers,
                    fails: r.fails,
                    blocked: r.blocked,
                    repeats: r.repeats,
                    ms: if r.ms > 0 {
                        r.ms
                    } else {
                        whole(1000.0 * (r.end.unwrap_or(0.0) - r.at.unwrap_or(0.0)))
                    },
                    tok,
                    tokens: tok.sum(),
                    procs: 1 + r.helpers,
                    memory: Some(
                        r.ids
                            .values()
                            .map(|u| u.fresh + u.write + u.read)
                            .max()
                            .unwrap_or(0),
                    ),
                    part: !r.ok && r.ms == 0,
                    live: self.open && i == last,
                    back: BACK.contains(&r.step.as_str()),
                    away: !r.ok && r.ended == Some(Ended::Unreachable),
                    hits: r.hits.clone(),
                    failed: r.failed.clone(),
                    ended: r.ended,
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Sum {
    pub tokens: i64,
    pub cost: f64,
    pub ms: i64,
    #[serde(flatten)]
    pub tok: Tokens,
}

/// Commands one agent ran again and again.
struct Again<'a> {
    n: i64,
    task: &'a str,
    often: Vec<(&'a String, i64)>,
    times: i64,
    searches: i64,
}

/// What a refresh found. Swapped in whole, so readers never wait for the reading.
#[derive(Debug, Default)]
pub struct Found {
    pub runs: Vec<Row>,
    pub totals: IndexMap<String, Sum>,
    pub tips: Vec<Value>,
    sessions: IndexMap<(String, String), Value>,
}

impl Found {
    /// The totals of one conversation so far.
    pub fn session(&self, fid: &str, session: &str) -> Option<Value> {
        self.sessions
            .get(&(fid.to_string(), session.to_string()))
            .cloned()
    }

    /// Cost and tokens of the last 7 days, today last.
    pub fn days(&self) -> Vec<Value> {
        let today = local(now()).date_naive();
        (0..7)
            .rev()
            .map(|i| {
                let day = today - chrono::Days::new(i);
                let xs = || self.runs.iter().filter(|x| x.at.is_some_and(|at| local(at).date_naive() == day));
                json!({"day": day.to_string(), "cost": round(xs().map(|x| x.cost).sum(), 2), "tokens": xs().map(|x| x.tokens).sum::<i64>()})
            })
            .collect()
    }

    /// Today's date and what it has cost so far, the same figure as in [`Found::days`].
    pub fn today(&self) -> (String, f64) {
        self.days()
            .last()
            .map(|d| (field(d, "day"), number(d, "cost")))
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub struct Usage {
    project: Arc<Project>,
    logs: IndexMap<(String, PathBuf), Log>,
}

/// What the counters need to know of a task: its id, its documents folder and its finished steps.
pub type Task = (String, PathBuf, Vec<String>);

impl std::fmt::Debug for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Usage")
            .field("logs", &self.logs.len())
            .finish_non_exhaustive()
    }
}

impl Usage {
    pub fn new(project: Arc<Project>) -> Usage {
        Usage {
            project,
            ..Usage::default()
        }
    }

    /// Reads what is new. None: nothing changed.
    pub fn refresh(&mut self, tasks: &[Task]) -> Option<Found> {
        let mut changed = false;
        for (fid, work, steps) in tasks {
            let mut files: Vec<PathBuf> = fs::read_dir(work.join("logs"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|x| x.path())
                .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
                .collect();
            files.sort();
            for p in files {
                let log = self
                    .logs
                    .entry((fid.clone(), p.clone()))
                    .or_insert_with(|| Log::new(&p));
                log.steps.clone_from(steps);
                changed |= log.update().unwrap_or(false);
            }
        }
        if !changed {
            return None;
        }
        let mut found = Found {
            runs: self
                .logs
                .iter()
                .flat_map(|((fid, _), log)| log.rows(&self.project, fid))
                .collect(),
            ..Found::default()
        };
        for x in &found.runs {
            let t = found.totals.entry(x.task.clone()).or_default();
            t.tokens += x.tokens;
            t.cost += x.cost;
            t.ms += x.ms;
            t.tok.add(x.tok);
        }
        found.sessions = self
            .logs
            .iter()
            .flat_map(|((fid, _), log)| {
                log.totals
                    .iter()
                    .map(|(s, t)| ((fid.clone(), s.clone()), t.json()))
            })
            .collect();
        found.tips = self.findings(&found.runs);
        Some(found)
    }

    /// Plain sentences on what looks inefficient, redundant or backwards, worst first. No AI: only counting.
    fn findings(&self, all: &[Row]) -> Vec<Value> {
        let runs: Vec<&Row> = all
            .iter()
            .filter(|x| !["explain", "draft", "skill"].contains(&x.step.as_str()))
            .collect();
        let logs = || {
            self.logs.iter().filter(|(_, log)| {
                !log.agent.starts_with("explain") && !log.agent.starts_with("draft")
            })
        };
        let total = Some(runs.iter().map(|x| x.cost).sum::<f64>())
            .filter(|x| *x > 0.0)
            .unwrap_or(1.0);
        let mut out: Vec<Value> = vec![];
        let mut add = |kind: &str,
                       title: String,
                       detail: String,
                       tip: &str,
                       cost: f64,
                       place: Value| {
            out.push(crate::util::merged(json!({"kind": kind, "title": title, "detail": detail, "tip": tip, "weight": round(cost, 3)}), place));
        };

        let back: Vec<&&Row> = runs.iter().filter(|x| x.back).collect();
        if !back.is_empty() {
            let mut by: IndexMap<&str, f64> = IndexMap::new();
            for x in &back {
                *by.entry(&x.step).or_default() += x.cost;
            }
            let cost: f64 = by.values().sum();
            by.sort_by(|_, a, _, b| b.total_cmp(a));
            let parts = join(
                by.iter()
                    .map(|(k, v)| format!("{}: ${v:.2}", step_name(k).to_lowercase())),
                "; ",
            );
            let tasks: BTreeSet<&str> = back.iter().map(|x| x.task.as_str()).collect();
            add(
                "backwards",
                format!(
                    "{:.0}% of the cost went on going back over finished work",
                    100.0 * cost / total
                ),
                format!("{parts}. Tasks: {}.", join(tasks, ", ")),
                "Read the plan of the task that went back most. What the builders had to ask, or got wrong, is usually missing there; adding it to prompts/plan.md stops it coming back.",
                cost,
                json!({}),
            );
        }

        let mut groups: IndexMap<&str, IndexMap<&str, Vec<&Row>>> = IndexMap::new();
        for x in &runs {
            groups
                .entry(&x.role)
                .or_default()
                .entry(&x.task)
                .or_default()
                .push(x);
        }
        let mut dear: IndexMap<&str, Vec<(f64, String, &str)>> = IndexMap::new();
        for (name, tasks) in &groups {
            let who = name.to_lowercase();
            let cost: Vec<(&str, f64)> = tasks
                .iter()
                .map(|(t, xs)| (*t, xs.iter().map(|x| x.cost).sum()))
                .collect();
            if cost.len() >= 3 {
                let usual = median(cost.iter().map(|x| x.1).collect());
                for (t, c) in cost
                    .iter()
                    .filter(|(_, c)| usual > 0.0 && *c > 1.8 * usual && c - usual > 0.5)
                {
                    dear.entry(t).or_default().push((
                        c - usual,
                        format!("{who} ${c:.2}, usually ${usual:.2}"),
                        name,
                    ));
                }
            }
            let fails_on = |xs: &[&Row]| xs.iter().map(|x| x.fails).sum::<i64>();
            let (cmds, fails) = (
                tasks.values().flatten().map(|x| x.tools).sum::<i64>(),
                tasks.values().map(|xs| fails_on(xs)).sum::<i64>(),
            );
            if cmds >= 20 && fails as f64 / cmds as f64 > 0.06 {
                let most = tasks.values().map(|xs| fails_on(xs)).max();
                let worst = tasks
                    .iter()
                    .find(|(_, xs)| Some(fails_on(xs)) == most)
                    .map_or("", |x| x.0);
                add(
                    "inefficient",
                    format!(
                        "{:.0}% of the {who}'s commands failed",
                        100.0 * fails as f64 / cmds as f64
                    ),
                    format!(
                        "{fails} of {cmds}, most of them on {worst}. {}.",
                        kinds(tasks.values().flatten().flat_map(|x| &x.failed))
                    ),
                    "Open that agent's activity to see which command it kept getting wrong, then put the right one in prompts/rules.md.",
                    total * 0.01 * fails as f64 / 10.0,
                    json!({"role": name, "task": worst}),
                );
            }
        }
        for (t, mut xs) in dear {
            xs.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            let extra: f64 = xs.iter().map(|x| x.0).sum();
            add(
                "inefficient",
                format!("{t} cost ${extra:.2} more than tasks usually do"),
                join(xs.iter().map(|x| &x.1), "; ") + ".",
                "Usually the task was too big for one go. When its brainstorm comes for approval, ask for a smaller version or split it into two tasks.",
                extra,
                json!({"task": t, "roles": xs.iter().map(|x| x.2).collect::<Vec<_>>()}),
            );
        }
        for x in runs
            .iter()
            .filter(|x| x.wait > 6 * 60000 && x.wait as f64 > 0.6 * x.ms as f64)
        {
            add(
                "inefficient",
                format!(
                    "The {} spent {} waiting for its own commands on {}",
                    x.role.to_lowercase(),
                    mins(x.wait),
                    x.task
                ),
                format!(
                    "{} in all, for {} commands.{}",
                    mins(x.ms),
                    x.cmds,
                    x.slowest.as_ref().map_or_else(String::new, |(what, ms)| {
                        let line = what.split_whitespace().collect::<Vec<_>>().join(" ");
                        let short = head(&line, 80);
                        let cut = if short.len() < line.len() { "…" } else { "" };
                        format!(" The slowest took {}: {short}{cut}", mins(*ms))
                    })
                ),
                "If the slowest was a whole test suite, the program runs its checks afterwards anyway. Tell the agent which tests to run with an input before that step. If it hung, find out why.",
                0.2,
                json!({"task": x.task, "role": x.role}),
            );
        }

        let mut seen: IndexMap<&str, IndexMap<&str, HashSet<String>>> = IndexMap::new();
        let mut again: IndexMap<String, Vec<Again>> = IndexMap::new();
        for ((task, _), log) in logs() {
            let (mut n, times): (IndexMap<&String, i64>, i64) =
                (IndexMap::new(), log.runs.iter().map(|r| r.repeats).sum());
            for (p, c) in log.runs.iter().flat_map(|r| &r.files) {
                *n.entry(p).or_default() += c;
                seen.entry(task)
                    .or_default()
                    .entry(p)
                    .or_default()
                    .insert(role(&self.project, &log.agent));
            }
            n.sort_by(|_, a, _, b| b.cmp(a));
            let often: Vec<_> = n.into_iter().take(4).filter(|x| x.1 >= 5).collect();
            if !often.is_empty() || times >= 3 {
                again
                    .entry(role(&self.project, &log.agent))
                    .or_default()
                    .push(Again {
                        n: often.iter().map(|x| x.1).sum::<i64>() + times,
                        task,
                        often,
                        times,
                        searches: log.runs.iter().map(|r| r.searches).sum(),
                    });
            }
        }
        for (who, mut xs) in again {
            xs.sort_by_key(|x| -x.n);
            let n = xs.iter().map(|x| x.task).collect::<HashSet<_>>().len();
            let top = &xs[0];
            let mut parts: Vec<String> = top
                .often
                .iter()
                .take(3)
                .map(|(p, c)| format!("{p} {c} times"))
                .collect();
            if top.times > 0 {
                parts.push(format!("{} commands were exact repeats", top.times));
            }
            if top.searches > 0 {
                parts.push(format!("{} searches in files, counted apart", top.searches));
            }
            add(
                "redundant",
                format!(
                    "The {} opened the same files again and again on {n} task{}",
                    who.to_lowercase(),
                    if n > 1 { "s" } else { "" }
                ),
                format!("Most on {}: {}.", top.task, parts.join("; ")),
                "Large files read in pieces cost tokens each time. Naming the exact functions in the plan avoids it.",
                0.02 * xs.iter().map(|x| x.n).sum::<i64>() as f64,
                json!({"task": top.task, "role": who}),
            );
        }
        for (task, files) in &seen {
            let shared: Vec<&str> = files
                .iter()
                .filter(|(p, who)| {
                    who.len() >= 4 && Path::new(p).extension().is_none_or(|e| e != "md")
                })
                .map(|x| *x.0)
                .collect();
            if shared.len() >= 3 {
                add(
                    "redundant",
                    format!(
                        "{} code files were read by four or more agents on {task}",
                        shared.len()
                    ),
                    format!(
                        "{}{}.",
                        shared[..shared.len().min(4)].join(", "),
                        if shared.len() > 4 { "…" } else { "" }
                    ),
                    "Every agent starts without what the others read. The plan can quote the few lines that matter, so builders and tester need not open them.",
                    0.03 * shared.len() as f64,
                    json!({"task": task}),
                );
            }
        }
        for (name, tasks) in &groups {
            let n: i64 = tasks.values().flatten().map(|x| x.blocked).sum();
            if n >= 2 {
                let parts = kinds(tasks.values().flatten().flat_map(|x| &x.hits));
                add(
                    "inefficient",
                    format!(
                        "The {} tried {n} things that are not allowed",
                        name.to_lowercase()
                    ),
                    format!(
                        "The program blocked them, so nothing happened, but each try cost a turn. {parts}."
                    ),
                    "Say the rule that was hit most more plainly in prompts/rules.md. If the example only reads, the guard is too strict: mend backend/src/guard.rs.",
                    0.02 * n as f64,
                    json!({"role": name}),
                );
            }
        }
        // an outage is nothing to mend in the project
        let cut: Vec<&&Row> = runs
            .iter()
            .filter(|x| !x.ok && !x.live && x.ended != Some(Ended::Unreachable))
            .collect();
        if !cut.is_empty() {
            let mut reasons: IndexMap<Option<Ended>, (i64, BTreeSet<String>)> = IndexMap::new();
            for x in &cut {
                let e = reasons.entry(x.ended).or_default();
                e.0 += 1;
                e.1.insert(format!("{} on {}", x.role.to_lowercase(), x.task));
            }
            reasons.sort_by(|_, a, _, b| b.0.cmp(&a.0));
            let parts = join(
                reasons.iter().map(|(why, (n, places))| {
                    let why = why.map_or(NO_REASON.0, Ended::label);
                    format!("{n} × {why} ({})", join(places, ", "))
                }),
                "; ",
            );
            // The reasons that the user ends a run for share their advice: give it once.
            let advice: IndexSet<&str> = reasons
                .keys()
                .map(|why| why.map_or(NO_REASON.1, Ended::advice))
                .collect();
            add(
                "backwards",
                format!(
                    "{} agent run{} cut off before finishing",
                    cut.len(),
                    if cut.len() > 1 { "s were" } else { " was" }
                ),
                format!("{parts}."),
                &join(advice, " "),
                cut.iter().map(|x| x.cost).sum::<f64>() + 0.05,
                json!({}),
            );
        }
        out.sort_by(|a, b| number(b, "weight").total_cmp(&number(a, "weight")));
        out.truncate(14);
        out
    }
}

fn join<T: std::fmt::Display>(all: impl IntoIterator<Item = T>, by: &str) -> String {
    all.into_iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(by)
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    let n = xs.len();
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        f64::midpoint(xs[n / 2 - 1], xs[n / 2])
    }
}

fn mins(ms: i64) -> String {
    if ms >= 60000 {
        format!("{:.0} min", ms as f64 / 60000.0)
    } else {
        format!("{:.0} s", ms as f64 / 1000.0)
    }
}

/// The names of all steps, for the page.
pub fn step_names() -> Map<String, Value> {
    STEP.iter()
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect()
}
