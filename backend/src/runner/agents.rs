//! Running agents: one process per turn, one conversation per agent, one result file per step.
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use indexmap::IndexSet;
use serde_json::{Value, json};

use super::{Go, Halt, Key, Runner, said};
use crate::ended::Ended;
use crate::envs;
use crate::os;
use crate::panel;
use crate::process::{self, Proc, hold};
use crate::state::{Agent, Pending, Question};
use crate::util::{
    field, fill, first, head, list, now, number, quoted, random_hex, realpath, strings, tail, text,
};

pub(super) const CONTINUE: &str = "You were interrupted. Carry on from where you stopped, and finish by writing the result file as instructed.";

enum Outcome {
    Ok,
    Budget,
    Auth,
    Limit,
    /// With what Claude Code said.
    Unreachable(String),
    Error,
}

impl Outcome {
    /// What Claude's own words come to, or None if it went well.
    fn ended(&self) -> Option<Ended> {
        match self {
            Outcome::Ok => None,
            Outcome::Budget => Some(Ended::Budget),
            Outcome::Auth => Some(Ended::Auth),
            Outcome::Limit => Some(Ended::Limit),
            Outcome::Unreachable(_) => Some(Ended::Unreachable),
            Outcome::Error => Some(Ended::Error),
        }
    }
}

/// Why a run is over without a good result, or None if it went well. The first that fits counts:
/// what the program or the user did comes before Claude's own words, as a Claude that is being
/// ended may still report a general error.
/// `said`: what Claude's own words come to, None if it went well. `cut`: what the program ended it for, if it did.
pub(super) fn why_ended(
    said: Option<Ended>,
    cut: Option<Ended>,
    stopping: bool,
    skip: Option<&str>,
) -> Option<Ended> {
    let said = said?;
    Some(match skip {
        _ if let Some(cut) = cut => cut,
        _ if stopping => Ended::Stopped,
        Some("hold") => Ended::Paused,
        Some(super::PUSH) => Ended::PushStopped,
        Some(_) => Ended::Dropped,
        None => said,
    })
}

/// What a step asks of an agent.
#[derive(Debug)]
pub struct Job<'a> {
    pub key: String,
    pub agent: String,
    pub opus: bool,
    pub prompt: String,
    /// Fields of the result besides the usual ones.
    pub fields: &'a str,
    pub budget: Option<f64>,
    /// Questions go to the planner instead of the user.
    pub decided: bool,
}

impl Job<'_> {
    pub fn opus<'a>(key: &str, agent: &str, prompt: String, fields: &'a str) -> Job<'a> {
        Job {
            key: key.into(),
            agent: agent.into(),
            opus: true,
            prompt,
            fields,
            budget: None,
            decided: false,
        }
    }
    pub fn builder(key: String, agent: String, prompt: String) -> Job<'static> {
        Job {
            key,
            agent,
            opus: false,
            prompt,
            fields: "",
            budget: None,
            decided: true,
        }
    }
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The options every use of Claude shares.
pub(super) fn claude(program: &str, model: &str) -> Command {
    let mut c = process::claude(program);
    c.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        model,
        "--permission-prompts",
        "none",
        "--setting-sources",
        "project",
        "--strict-mcp-config",
    ]);
    c.stdin(Stdio::piped());
    c
}

/// Goes over each JSON line that Claude prints and copies everything to the log. Returns the end of what was not JSON.
pub(super) fn follow(
    pipe: impl std::io::Read,
    raw: &mut fs::File,
    mut each: impl FnMut(&Value),
) -> String {
    let (mut pipe, mut line, mut rest) = (BufReader::new(pipe), Vec::new(), String::new());
    while pipe.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        let _ = raw.write_all(&line);
        match serde_json::from_slice::<Value>(&line) {
            Ok(d) => each(&d),
            Err(_) => rest = tail(&(rest + &String::from_utf8_lossy(&line)), 500).to_string(),
        }
        line.clear();
    }
    rest
}

/// Opens `logs/<name>.jsonl` in a work folder and writes the line that says what comes next.
pub(super) fn open_log_in(work: &Path, name: &str, mut mark: Value) -> std::io::Result<fs::File> {
    let dir = work.join("logs");
    fs::create_dir_all(&dir)?;
    let mut raw = OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join(format!("{name}.jsonl")))?;
    (mark["type"], mark["at"]) = (json!("autobuild"), json!(now()));
    write!(raw, "\n{mark}\n")?;
    Ok(raw)
}

/// Writes to an agent's log why its run ended without a good result.
pub(super) fn write_end(raw: &mut fs::File, agent: &str, why: Ended) {
    // A line break first: a Claude that was ended may have left half a line.
    let mark = json!({"type": "autobuild", "ended": why, "at": now()});
    if let Err(e) = write!(raw, "\n{mark}\n") {
        tracing::warn!(agent, error = %e, "could not write why the run ended");
    }
}

/// The hook that keeps an agent's edits inside its folders. guard.rs answers it.
pub(super) fn guard_hook(program: &Path) -> Value {
    let command = format!("{} guard", quoted(&os::slashes(&program.to_string_lossy())));
    json!({"PreToolUse": [{"matcher": "Edit|Write|MultiEdit|NotebookEdit|Bash", "hooks": [{"type": "command", "command": command, "timeout": 10}]}]})
}

impl Runner {
    /// An agent's log, with a line that says what it is about to do. usage.rs reads this.
    pub(super) fn open_log(&self, fid: &str, name: &str, mark: Value) -> std::io::Result<fs::File> {
        open_log_in(&self.read(fid, crate::state::Feature::work), name, mark)
    }

    /// Fills in a prompt from the prompts.
    pub fn fill(&self, prompt: &str, fid: &str, more: &[(&str, String)]) -> Go<String> {
        let mut all: Vec<(&str, String)> = self.read(fid, |f| {
            let env = |x: fn(&crate::state::Env) -> &String| {
                f.env
                    .as_ref()
                    .map_or_else(|| "None".into(), |e| x(e).clone())
            };
            vec![
                ("id", f.id.clone()),
                ("title", f.title.clone()),
                ("line", f.line.clone()),
                ("ws", env(|e| &e.ws)),
                ("branch", env(|e| &e.branch)),
                (
                    "base",
                    f.base.clone().unwrap_or_else(|| self.ctx.project.base()),
                ),
                ("work", f.work.clone().unwrap_or_default()),
                (
                    "note",
                    if f.note.is_empty() {
                        "none".into()
                    } else {
                        f.note.clone()
                    },
                ),
            ]
        });
        all.extend([
            ("root", self.ctx.root.display().to_string()),
            ("browser", self.ctx.browser().display().to_string()),
            ("name", self.ctx.project.name.clone()),
            (
                "requirements",
                self.ctx.requirements().display().to_string(),
            ),
            ("repos", self.repos()),
        ]);
        all.extend(more.iter().cloned());
        Ok(
            fill(&self.ctx.prompt(prompt), &all)
                .map_err(|e| format!("prompts/{prompt}.md: {e}"))?,
        )
    }

    /// The repos as a list for the agents.
    fn repos(&self) -> String {
        let all = self.ctx.project.repos.iter();
        let one = |r: &crate::project::Repo| {
            format!(
                "- `{}` ({}): lanes begin with `{}-`. The user's own checkout is `{}`.",
                r.key,
                r.name,
                r.id,
                self.ctx.repo(r).display()
            )
        };
        all.map(one).collect::<Vec<_>>().join("\n")
    }

    /// What a builder is told about the checks that follow its turn.
    pub fn checks_after(&self, fid: &str, repo: &str) -> String {
        let skipped = self.read(fid, |f| f.skips.iter().any(|x| x == "checks"));
        let checks = self.ctx.project.repo(repo).map(|r| &r.checks);
        let Some(checks) = checks.filter(|x| !skipped && !x.is_empty()) else {
            return "The program runs no checks on this repo for this task, so run the project's own tests yourself.".into();
        };
        let one = |c: &crate::project::Check| {
            let only = if c.when.is_empty() {
                String::new()
            } else {
                format!(" (only if {} changed)", c.when)
            };
            format!("\n- {}: `{}`{only}", c.name, c.run)
        };
        format!(
            "Of the tests, run only those for the files you touched, because the program runs these checks afterwards and sends back what fails. That also meets a standing rule to run them all. If such a rule names a check that is not in this list, run that one yourself.{}",
            checks.iter().map(one).collect::<String>()
        )
    }

    /// What agents may read without asking, and what never. The user's own .env files may hold real passwords,
    /// and the task list holds the user's private notes, as do its spare copy and damaged files set aside.
    /// The .env files are looked up now, so one that appears during a turn is refused from the next one on.
    pub(super) fn may_read(&self) -> (Vec<String>, Vec<String>) {
        let ctx = &self.ctx;
        let rule = |at: &std::path::Path, more: &str| format!("Read(/{}{more})", os::rule_path(at));
        // A repo may lie outside the project's folder, or be a link.
        let repos: Vec<PathBuf> = ctx
            .project
            .repos
            .iter()
            .map(|r| realpath(&ctx.repo(r)))
            .collect();
        // The top one also before it exists.
        let mut never: IndexSet<String> = repos.iter().map(|x| rule(&x.join(".env"), "")).collect();
        never.insert(rule(&ctx.url_file, ""));
        let lists = [
            ctx.state(),
            ctx.state_tmp(),
            ctx.state_spare(),
            ctx.state_spare_tmp(),
        ];
        never.extend(lists.map(|x| rule(&x, "")));
        never.insert(rule(&ctx.data, "/state.damaged-*.json"));
        // Not the data folder: the tasks' copies are there, and agents need their .env files.
        let starts = [std::slice::from_ref(&ctx.root), &repos].concat();
        let found = envs::env_files(&starts, &realpath(&ctx.data));
        never.extend(found.iter().map(|x| rule(x, "")));
        let allowed = [rule(&ctx.root, "/**"), rule(&ctx.project.dir, "/**")];
        (allowed.into(), never.into_iter().collect())
    }

    /// Run one turn of an agent's session, resuming it if it exists.
    fn turn(
        self: &Arc<Self>,
        fid: &str,
        name: &str,
        mut msg: String,
        budget: f64,
        step: &str,
    ) -> Go<()> {
        let mut errors = 0;
        loop {
            self.gate(Some(fid))?;
            let left = budget - self.read(fid, |f| f.agents[name].cost);
            if left <= 0.02 {
                return Err(Halt::Budget);
            }
            let r = self.launch(fid, name, &msg, left, step)?;
            let mut c = self.lock();
            c.halted_now(Some(fid))?;
            match r {
                Outcome::Ok => return Ok(()),
                Outcome::Budget => return Err(Halt::Budget),
                Outcome::Auth => c.pause(
                    "Claude is signed out. Run `claude auth login`, then press Resume.",
                    false,
                ),
                Outcome::Limit | Outcome::Unreachable(_) => {}
                Outcome::Error => {
                    errors += 1;
                    if errors >= 4 {
                        let why = c.f(fid).agents[name]
                            .error
                            .clone()
                            .unwrap_or_else(|| "unknown error".into());
                        return Err(Halt::Failed(format!("{name} could not run: {why}")));
                    }
                    let end = now() + 30.0 * f64::from(errors) * self.ctx.pace;
                    while now() < end && c.halted_now(Some(fid)).is_ok() {
                        c = self.nap(c, Duration::from_secs_f64((end - now()).max(0.01)));
                    }
                }
            }
            let sent = c.f(fid).pending.get(step).is_some_and(|p| p.sent);
            let a = &mut c.fm(fid).agents[name];
            if a.session.is_none() {
                a.new_session = new_id();
            } else if sent {
                msg = CONTINUE.into();
            }
        }
    }

    fn launch(
        self: &Arc<Self>,
        fid: &str,
        name: &str,
        msg: &str,
        left: f64,
        step: &str,
    ) -> Go<Outcome> {
        let f = self.read(fid, Clone::clone);
        let (a, work) = (&f.agents[name], f.work.clone().unwrap_or_default());
        let env = f
            .env
            .as_ref()
            .ok_or_else(|| "the task has no workspace".to_string())?;
        let (ctx, (mut allow, deny)) = (&self.ctx, self.may_read());
        allow.extend([
            format!("Read(/{})", os::rule_path(&ctx.browser())),
            "Read(~/.claude/skills/**)".into(),
            "Read(~/.claude/project-context/**)".into(),
        ]);
        // Claude Code's own memory is off: it asks agents to write in the user's home, which the guard blocks.
        let settings = json!({
            "autoMemoryEnabled": false,
            "permissions": {"allow": allow, "deny": deny},
            "hooks": guard_hook(&ctx.program)});
        let mut cmd = claude(&ctx.tools.claude, &a.model);
        cmd.args([
            "--permission-mode",
            "auto",
            "--settings",
            &settings.to_string(),
            "--max-budget-usd",
            &format!("{left:.2}"),
            "--add-dir",
            &work,
        ]);
        for x in crate::skills::for_agents(ctx) {
            cmd.arg("--plugin-dir").arg(x);
        }
        // the reviewer changes nothing: no editing, and the guard keeps it out of the code
        let reviewer = name.starts_with("reviewer-");
        if reviewer {
            cmd.args(["--disallowedTools", "Agent", "Edit"]);
        } else if ctx.project.of_agent(name).is_some() || name.starts_with("tester") {
            cmd.args(["--disallowedTools", "Agent"]);
        }
        match &a.session {
            Some(s) => cmd.args(["--resume", s]),
            None => cmd.args(["--session-id", &a.new_session]),
        };
        cmd.current_dir(&env.ws)
            .env(
                "AUTOBUILD_WRITABLE",
                std::env::join_paths(if reviewer {
                    vec![&work]
                } else {
                    vec![&env.ws, &work]
                })
                .map_err(|e| e.to_string())?,
            )
            .env("AUTOBUILD_OFF_LIMITS", ctx.project.off_limits.join("\n"));
        if let Some(chrome) = os::chrome() {
            cmd.env("MIDAS_CHROME", chrome);
        }
        let mut raw = self.open_log(fid, name, json!({"step": step}))?;
        let began = now();
        let (p, pipe) = Proc::piped(cmd)?;
        let key: Key = (fid.into(), name.into());
        let stopped = {
            let mut c = self.lock();
            c.procs.insert(key.clone(), p.clone());
            c.live.insert(key.clone(), true);
            c.heard.insert(key.clone(), now());
            c.fm(fid).agents[name].status = "working".into();
            c.halted_now(Some(fid)).is_err()
        };
        if stopped {
            p.kill();
        }
        let silent = Arc::new(AtomicBool::new(false));
        self.watchdog(&key, &p, &silent);
        self.lock().send(&key, msg);
        let mut outcome = Outcome::Error;
        let rest = follow(pipe, &mut raw, |d| {
            self.hear(&key, step, d, &p, &mut outcome, began);
        });
        p.wait();
        let mut c = self.lock();
        c.procs.remove(&key);
        c.live.remove(&key);
        c.heard.remove(&key);
        if let Some(a) = c.fm(fid).agents.get_mut(name) {
            a.status = "idle".into();
            if matches!(outcome, Outcome::Error) && !rest.is_empty() {
                a.error = Some(rest);
            }
        }
        let why = why_ended(
            outcome.ended(),
            silent.load(Ordering::Relaxed).then_some(Ended::Silent),
            c.stopping,
            c.f(fid).skip.as_deref(),
        );
        if let Outcome::Unreachable(said) = &outcome
            && c.halted_now(Some(fid)).is_ok()
        {
            c.unreachable(began, said);
        }
        c.save();
        drop(c);
        if let Some(why) = why {
            write_end(&mut raw, name, why);
        }
        Ok(outcome)
    }

    /// Ends an agent that has said nothing for 45 minutes, and notes in `silent` that it did.
    fn watchdog(self: &Arc<Self>, key: &Key, p: &Arc<Proc>, silent: &Arc<AtomicBool>) {
        let (me, key, p, silent) = (self.clone(), key.clone(), p.clone(), silent.clone());
        std::thread::spawn(move || {
            while p.wait_for(Duration::from_secs(5)).is_none() {
                let mut c = me.lock();
                if c.heard.get(&key).is_some_and(|at| now() - at > 45.0 * 60.0) {
                    if let Some(a) = c.fm(&key.0).agents.get_mut(&key.1) {
                        a.error = Some("silent for 45 minutes".into());
                    }
                    silent.store(true, Ordering::Relaxed);
                    drop(c); // ending it can take a while
                    p.kill();
                }
            }
        });
    }

    /// One line of an agent's output.
    fn hear(&self, key: &Key, step: &str, d: &Value, p: &Proc, outcome: &mut Outcome, began: f64) {
        let mut c = self.lock();
        if let Some(at) = c.heard.get_mut(key) {
            *at = now();
        }
        let (fid, name) = (&key.0, &key.1);
        c.reached(began, d);
        match d["type"].as_str().unwrap_or("") {
            "system" if d["subtype"] == "init" => {
                if let Some(a) = c.fm(fid).agents.get_mut(name) {
                    a.session = d["session_id"].as_str().map(String::from);
                }
                c.save();
            }
            "assistant" => {
                if let Some(pend) = c.fm(fid).pending.get_mut(step).filter(|x| !x.sent) {
                    pend.sent = true;
                    c.save();
                }
                for x in list(&d["message"], "content") {
                    if x["type"] == "text" && !field(x, "text").trim().is_empty() {
                        c.log(key, head(field(x, "text").trim(), 1500).into());
                    } else if x["type"] == "tool_use" {
                        let what = first(
                            &x["input"],
                            &["description", "file_path", "pattern", "query"],
                        );
                        c.log(key, format!("· {} {}", field(x, "name"), head(&what, 140)));
                    }
                }
            }
            "rate_limit_event" => {
                if c.note_limit(&d["rate_limit_info"]) {
                    *outcome = Outcome::Limit;
                }
            }
            "result" => {
                let mut error = None;
                *outcome = match Ended::of(d) {
                    None => Outcome::Ok,
                    Some(Ended::Budget) => Outcome::Budget,
                    Some(Ended::Limit) => {
                        if c.s.limit.until() < now() {
                            c.s.limit.until = Some(now() + 1800.0);
                        }
                        Outcome::Limit
                    }
                    Some(Ended::Auth) => Outcome::Auth,
                    Some(_) if matches!(outcome, Outcome::Limit) => Outcome::Limit,
                    Some(Ended::Unreachable) => Outcome::Unreachable(
                        head(&first(d, &["result", "errors"]), 300).to_string(),
                    ),
                    Some(
                        Ended::Stopped
                        | Ended::Paused
                        | Ended::Dropped
                        | Ended::Silent
                        | Ended::Error
                        | Ended::PushStopped
                        | Ended::Late,
                    ) => {
                        error = Some(head(&first(d, &["result", "errors"]), 300).to_string());
                        Outcome::Error
                    }
                };
                if let Some(a) = c.fm(fid).agents.get_mut(name) {
                    a.cost = a.cost.max(number(d, "total_cost_usd"));
                    a.error = error.or(a.error.take());
                }
                c.live.insert(key.clone(), false);
                p.close();
            }
            _ => {}
        }
    }

    /// Run an agent until its result file says done. Finished steps are remembered, so a restart skips them.
    pub fn step(self: &Arc<Self>, fid: &str, job: Job) -> Go<Value> {
        let Job {
            key,
            agent,
            prompt,
            fields,
            ..
        } = job;
        let budget = job.budget.unwrap_or(self.ctx.cfg().agent_budget_usd);
        let out_path: PathBuf = {
            let mut c = self.lock();
            if let Some(done) = c.f(fid).steps.get(&key) {
                return Ok(done.clone());
            }
            let cfg = self.ctx.cfg();
            let model = if job.opus { &cfg.opus } else { &cfg.sonnet };
            let f = c.fm(fid);
            f.agents.entry(agent.clone()).or_insert_with(|| Agent {
                model: model.clone(),
                session: None,
                new_session: new_id(),
                cost: 0.0,
                status: "idle".into(),
                error: None,
            });
            f.work().join("out").join(format!("{agent}.json"))
        };
        fs::create_dir_all(out_path.parent().unwrap_or(&out_path))?;
        let read = || {
            let o: Value = serde_json::from_slice(&fs::read(&out_path).ok()?).ok()?;
            ["done", "question", "failed"]
                .contains(&o["status"].as_str()?)
                .then_some(o)
        };
        let turn = hold(&self.turns)
            .entry((fid.into(), agent.clone()))
            .or_default()
            .clone();
        let _mine = hold(&turn);
        let (pend, session, mail) = self.read(fid, |f| {
            (
                f.pending.get(&key).cloned(),
                f.agents.get(&agent).is_some_and(|a| a.session.is_some()),
                f.mail.get(&agent).is_some_and(|m| !m.is_empty()),
            )
        });
        let mut out = None;
        let mut msg = if let Some(p) = pend {
            // restarted in the middle of this step
            // Mail is read only before a turn, so a result written before it does not
            // count. A question still does: the mail goes along with its answers.
            out = p
                .sent
                .then(read)
                .flatten()
                .filter(|o| !mail || o["status"] == "question");
            if p.sent && session {
                CONTINUE.into()
            } else {
                p.msg
            }
        } else {
            let _ = fs::remove_file(&out_path);
            let prompt = prompt + &self.lock().by_hand(fid);
            if session {
                format!(
                    "{prompt}\n\nWrite the result file again when done. Fields besides the usual ones: {}",
                    if fields.is_empty() { "none" } else { fields }
                )
            } else {
                self.fill(
                    "rules",
                    fid,
                    &[
                        ("out", out_path.display().to_string()),
                        ("fields", fields.into()),
                    ],
                )? + "\n\n---\n\n"
                    + &prompt
            }
        };
        let mut misses = 0;
        loop {
            let done = if let Some(o) = out.take() {
                o
            } else {
                {
                    let mut c = self.lock();
                    msg += &c.extras(fid, &key, &agent);
                    c.fm(fid).pending.insert(
                        key.clone(),
                        Pending {
                            msg: msg.clone(),
                            sent: false,
                        },
                    );
                    c.save();
                }
                let _ = fs::remove_file(&out_path);
                self.turn(fid, &agent, msg.clone(), budget, &key)?;
                let Some(o) = read() else {
                    misses += 1;
                    if misses > 2 {
                        return Err(Halt::Failed(format!(
                            "{agent} did not produce a valid result"
                        )));
                    }
                    msg = format!(
                        "Your turn ended without a valid result file. Write {} now, as valid JSON in the format given at the start.",
                        out_path.display()
                    );
                    continue;
                };
                o
            };
            if done["status"] == "failed" {
                return Err(Halt::Failed(format!(
                    "{agent}: {}",
                    Some(field(&done, "summary"))
                        .filter(|x| !x.is_empty())
                        .unwrap_or_else(|| "failed".into())
                )));
            }
            if done["status"] == "question" {
                let qs: Vec<Value> = list(&done, "questions")
                    .iter()
                    .filter(|q| !field(q, "question").is_empty())
                    .cloned()
                    .collect();
                let answers = if job.decided {
                    self.decide(fid, &qs)?
                } else {
                    self.ask(fid, &agent, &qs)?
                };
                msg = format!("Answers:\n{answers}\n\nCarry on, then write the result file again.");
                continue;
            }
            let mut c = self.lock();
            let f = c.fm(fid);
            f.steps.insert(key.clone(), done.clone());
            f.pending.shift_remove(&key);
            f.decisions.extend(
                strings(&done, "decisions")
                    .iter()
                    .map(|d| format!("{d} ({agent})")),
            );
            c.save();
            return Ok(done);
        }
    }

    /// Put questions to the user. No reply in time: use the recommendation, or park the feature.
    fn ask(self: &Arc<Self>, fid: &str, agent: &str, qs: &[Value]) -> Go<String> {
        let minutes = self.ctx.cfg().reply_minutes;
        let mut ids: IndexSet<String> = IndexSet::new();
        {
            let mut c = self.lock();
            let round = c.f(fid).round;
            for q in qs {
                let text_ = field(q, "question");
                let id = crate::util::short_hash(&format!("{fid}{round}{agent}{text_}"), 10);
                if !c.s.questions.iter().any(|x| x.id == id) {
                    let deadline = c.reply_by();
                    let on_timeout = Some(field(q, "on_timeout"))
                        .filter(|x| !x.is_empty())
                        .unwrap_or_else(|| "recommended".into());
                    c.s.questions.push(Question {
                        id: id.clone(),
                        feature: fid.into(),
                        agent: agent.into(),
                        question: text_,
                        why: field(q, "why"),
                        options: list(q, "options").iter().map(|x| json!(text(x))).collect(),
                        recommended: field(q, "recommended"),
                        on_timeout,
                        deadline,
                        answer: None,
                        state: "open".into(),
                    });
                }
                ids.insert(id);
            }
            c.save();
            let first =
                c.s.questions
                    .iter()
                    .filter(|q| ids.contains(&q.id))
                    .collect::<Vec<_>>();
            // in auto mode most answers come at once, so there is nothing to tell the user
            let alone = c.s.auto_mode.decides() && first.iter().all(|q| q.can_guess());
            if !alone && first.iter().any(|q| q.state == "open") {
                let asks = format!(
                    "{fid}: the {} asks: {}",
                    panel::title(&self.ctx.project, agent),
                    first[0].question
                );
                c.event(&format!(
                    "{fid}: {} question(s) for you, {minutes} minutes to reply",
                    ids.len()
                ));
                c.alert(&asks);
            }
            c.report();
        }
        loop {
            self.gate(Some(fid))?;
            let mut c = self.lock();
            let alone = c.s.auto_mode.decides(); // nobody is there to wait for
            for q in c.s.questions.iter_mut().filter(|q| {
                ids.contains(&q.id) && q.state == "open" && (alone || now() > q.deadline)
            }) {
                if q.can_guess() {
                    (q.state, q.answer) = ("auto".into(), Some(q.recommended.clone()));
                } else {
                    q.state = "parked".into();
                }
            }
            if !c
                .s
                .questions
                .iter()
                .any(|q| ids.contains(&q.id) && q.state == "open")
            {
                c.save();
                break;
            }
            drop(self.nap(c, Duration::from_secs(5)));
        }
        let c = self.lock();
        let mine: Vec<&Question> = ids
            .iter()
            .filter_map(|id| c.s.questions.iter().find(|q| q.id == *id))
            .collect();
        if mine.iter().any(|q| q.state == "parked") {
            return Err(Halt::Parked);
        }
        let line = |q: &&Question| {
            let how = if q.state == "auto" {
                "The user did not reply in time. Go with your recommendation: "
            } else {
                "The user says: "
            };
            format!(
                "- {}\n  {how}{}",
                q.question,
                q.answer.as_deref().unwrap_or("")
            )
        };
        Ok(mine.iter().map(line).collect::<Vec<_>>().join("\n"))
    }

    /// A builder is stuck: the Opus planner settles it, and asks the user only if it must.
    fn decide(self: &Arc<Self>, fid: &str, qs: &[Value]) -> Go<String> {
        let lines: Vec<String> = qs
            .iter()
            .map(|q| {
                format!(
                    "- {} Options: {}. Builder recommends: {}",
                    field(q, "question"),
                    field(q, "options"),
                    field(q, "recommended")
                )
            })
            .collect();
        let text = lines.join("\n");
        let prompt = format!(
            "A builder needs a decision. Settle it, update plan.md and decisions.md if they change, and put the full answer for the builder in `answer`.\n{text}"
        );
        let out = self.step(
            fid,
            Job::opus(
                &format!("decide-{}", crate::util::short_hash(&text, 8)),
                "planner",
                prompt,
                r#""answer": "...""#,
            ),
        )?;
        Ok(Some(first(&out, &["answer", "summary"]))
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| "Use your recommendation.".into()))
    }
}

impl super::Core {
    /// What the user wants this agent to know: input placed before this step, and messages left while it was idle.
    fn extras(&mut self, fid: &str, key: &str, agent: &str) -> String {
        let kind = key.split('-').next().unwrap_or("");
        let step = if kind == "spec" { "brainstorm" } else { kind };
        let f = self.fm(fid);
        let mut out = f.mail.shift_remove(agent).unwrap_or_default();
        let round = f.round;
        for x in f.inputs.iter_mut().filter(|x| x.before == step) {
            if x.to.is_empty()
                || step == "build" && x.round == round && !x.to.iter().any(|a| a == agent)
            {
                x.to.push(agent.into());
                x.round = round;
                out.push(x.text.clone());
            }
        }
        if out.is_empty() {
            return String::new();
        }
        format!(
            "\n\nThe user added this for you. It takes precedence over the documents:\n{}",
            out.iter()
                .map(|x| format!("- {x}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    pub(super) fn add_input(&mut self, fid: &str, before: &str, text: &str) {
        let f = self.fm(fid);
        f.inputs.push(crate::state::Input {
            id: random_hex(3),
            before: before.into(),
            text: text.into(),
            at: now(),
            to: vec![],
            round: f.round,
        });
    }
}

/// The first line to a Claude that has just been started.
pub(super) fn begin(p: &Proc, prompt: &str) -> bool {
    p.write(&said(prompt))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_program_or_the_user_did_comes_before_claudes_words() {
        use Outcome::{Auth, Budget, Error, Limit, Ok, Unreachable};
        let silent = Some(Ended::Silent);
        let late = Some(Ended::Late);
        let push = Some(super::super::PUSH);
        for (outcome, cut, stopping, skip, want) in [
            (Ok, silent, true, Some("hold"), None),
            (Ok, silent, false, None, None),
            (Ok, late, false, None, None),
            (Error, silent, true, Some("hold"), Some(Ended::Silent)),
            (Error, late, false, Some("hold"), Some(Ended::Late)),
            (Error, None, true, Some("hold"), Some(Ended::Stopped)),
            (Error, None, true, None, Some(Ended::Stopped)),
            (Limit, None, false, Some("hold"), Some(Ended::Paused)),
            (Error, None, false, push, Some(Ended::PushStopped)),
            (Error, None, false, Some("skip"), Some(Ended::Dropped)),
            (Error, None, false, Some("delete"), Some(Ended::Dropped)),
            (Budget, None, false, None, Some(Ended::Budget)),
            (Auth, None, false, None, Some(Ended::Auth)),
            (Limit, None, false, None, Some(Ended::Limit)),
            (Error, None, false, None, Some(Ended::Error)),
            (
                Unreachable(String::new()),
                None,
                false,
                None,
                Some(Ended::Unreachable),
            ),
            (
                Unreachable(String::new()),
                None,
                false,
                Some("hold"),
                Some(Ended::Paused),
            ),
        ] {
            assert_eq!(why_ended(outcome.ended(), cut, stopping, skip), want);
        }
    }
}
