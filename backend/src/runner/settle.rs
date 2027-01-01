//! Settling a conflict with the latest of the target branch: an agent merges the two sides in a folder of its own, and
//! the project's checks have to pass before the task's branch keeps the result. Used by the push and by the landing.
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use serde_json::json;

use super::agents::{CONTINUE, begin, claude, follow, guard_hook, why_ended, write_end};
use super::land::devs;
use super::{Go, Halt, Key, Runner};
use crate::conflict::{Conflict, Desk, jump, listed};
use crate::ended::{Ended, limit_said};
use crate::envs::Failures;
use crate::os;
use crate::process::Proc;
use crate::saving;
use crate::state::{Env, Move};
use crate::util::{field, first, head, list, now, number, tail, truthy};

/// How often the agent hears what is still wrong before it is given up.
const ROUNDS: usize = 3;
/// How long the agent may take for one answer.
const TIME: Duration = Duration::from_secs(3600);
const AGENT: &str = "settler";
const LIMIT: &str =
    "Claude usage is used up for now, so the conflict was not settled. Try again after the reset.";
const AWAY: &str = "Claude cannot be reached, so the conflict was not settled. Try again when the connection is back.";

/// Who asked for the merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum For {
    /// The user pressed Push. It goes on while building is paused, as the user is waiting for it.
    Push,
    /// *Review and merge for me*, which takes its turn like any other work.
    Landing,
}

/// The agent's conversation about one conflict.
struct Talk {
    session: String,
    begun: bool,
    /// What it cost so far.
    cost: f64,
}

enum Said {
    Done(String),
    Limit,
    /// With what Claude Code said.
    Unreachable(String),
}

impl Runner {
    /// Settle a conflict and move the task's branch in `repo` from `sha` to the merge. If that does not work, everything
    /// is as it was before. Returns the merge commit.
    pub(super) fn settle(
        &self,
        fid: &str,
        env: &mut Env,
        repo: &str,
        sha: &str,
        conflict: &Conflict,
        by: For,
    ) -> Go<String> {
        if conflict.off_limits() {
            return Err(Halt::Failed(conflict.why.clone()));
        }
        {
            let mut c = self.lock();
            let g = &mut c.fm(fid).git;
            (g.since, g.clash) = (Some(now()), false);
        }
        let mut at = sha.to_string();
        let mut done = self.settle_in(fid, env, repo, &mut at, sha, conflict, by);
        let mut back = Ok(());
        if done.is_ok()
            && let Err(e) = saving::took_in(env, repo, &conflict.new, Some(&at))
        {
            done = Err(e.into());
        }
        if done.is_err() && at != sha {
            back = jump(env, repo, &at, sha);
        }
        let mut c = self.lock();
        let g = &mut c.fm(fid).git;
        g.settled();
        g.clash = matches!(done, Err(Halt::Failed(_)));
        if done.is_ok() {
            g.advice.clear();
        }
        let out = match (done, back) {
            (Ok(said), _) => {
                c.fm(fid).env = Some(env.clone());
                c.event(&format!(
                    "{fid}: settled the conflict with the latest {} in {}. {}",
                    env.target(repo).trim_start_matches("origin/"),
                    conflict.files.join(", "),
                    head(&said, 600)
                ));
                Ok(at)
            }
            (Err(Halt::Failed(why)), Ok(())) => Err(Halt::Failed(format!(
                "{why}\nNothing was pushed, and the task's files are as they were."
            ))),
            (Err(Halt::Failed(why)), Err(x)) => Err(Halt::Failed(format!(
                "{why}\nNothing was pushed, but the unfinished merge is still in the task's branch: {x}"
            ))),
            (Err(e), _) => Err(e),
        };
        c.save();
        out
    }

    /// `at` is where the task's branch stands, whatever comes of it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one merge, passed on as they are"
    )]
    fn settle_in(
        &self,
        fid: &str,
        env: &Env,
        repo: &str,
        at: &mut String,
        sha: &str,
        conflict: &Conflict,
        by: For,
    ) -> Go<String> {
        let desk = Desk::open(env, repo, sha, conflict)?;
        let dev = env.target(repo).trim_start_matches("origin/").to_string();
        let base = saving::git(env, repo, &["merge-base", sha, &conflict.new])?;
        let mut ask = self.fill(
            "settle",
            fid,
            &[
                ("repo", repo.into()),
                ("target", env.target(repo).into()),
                ("files", listed(&desk.marked())),
                ("base", base.trim().into()),
            ],
        )?;
        let advice = self.read(fid, |f| f.git.advice.clone());
        if !advice.is_empty() {
            let _ = write!(
                ask,
                "\n\n**The user decided this about the conflict.** Follow it where the two sides cannot both be kept:\n{advice}"
            );
        }
        let mut talk = Talk {
            session: uuid::Uuid::new_v4().to_string(),
            begun: false,
            cost: 0.0,
        };
        let text = format!(
            "Merge branch '{}' into {}\n\nBoth had changed the same places. Settled by an agent in:\n{}",
            dev,
            env.branch,
            conflict.files.join("\n")
        );
        let mut wrong = String::new();
        for _ in 0..ROUNDS {
            let doing = format!("settling the conflict with the latest {dev} (Opus)");
            self.doing(fid, by, &doing);
            let said = self.hear_settler(fid, &desk, &mut talk, ask, by)?;
            if let Some(why) = said.trim().strip_prefix("CANNOT:") {
                return Err(Halt::Failed(format!(
                    "The latest {dev} and this task want opposite things, so you have to decide. {}",
                    head(why.trim(), 1500)
                )));
            }
            let mut open = desk.marked();
            open.retain(|x| !x.places.is_empty());
            if !open.is_empty() {
                let names: Vec<&str> = open.iter().map(|x| x.file.as_str()).collect();
                wrong = format!("conflicts are left in {}.", names.join(", "));
                ask = format!(
                    "These files still hold marks of the conflict:\n{}\nSettle them, then answer again.",
                    listed(&open)
                );
                continue;
            }
            let made = desk.commit(&text)?;
            {
                // written down first: if the program ends during the checks, the next one takes it back
                let mut c = self.lock();
                c.fm(fid).git.back = Some(Move {
                    repo: repo.into(),
                    from: made.clone(),
                    to: sha.into(),
                });
                c.save();
            }
            jump(env, repo, at, &made)?;
            at.clone_from(&made);
            let mut merged = env.clone();
            saving::took_in(&mut merged, repo, &conflict.new, Some(&made))?;
            let bad = self.checked(fid, &merged, by)?;
            if bad.is_empty() {
                return Ok(said);
            }
            let names = bad.keys().cloned().collect::<Vec<_>>().join(", ");
            wrong = format!("these checks fail: {names}.\n{}", few(&bad, 5));
            ask = format!(
                "The merge is made, but these checks fail with it. Mend it in the same folder, then answer again.\n{}",
                few(&bad, 60)
            );
        }
        Err(Halt::Failed(format!(
            "An agent merged the latest {dev} into this task, but {wrong}"
        )))
    }

    /// Run the checks with what came in, unless the user passed over them. Returns the new failures.
    pub(super) fn checked(&self, fid: &str, env: &Env, by: For) -> Go<Failures> {
        let passed_over = self.read(fid, |f| {
            f.skips.iter().any(|x| x == "checks") || f.mark("checks").is_some()
        });
        if passed_over {
            return Ok(Failures::new());
        }
        self.restore_for(fid, env, by)?;
        let doing = format!(
            "running lint, tests and builds again, with the latest {} (no AI)",
            devs(env)
        );
        self.doing(fid, by, &doing);
        if by == For::Landing {
            self.savable(fid)?;
        }
        let found = self.ws.checks(env, &|| self.cancelled(fid))?;
        let mut c = self.lock();
        c.halted_now(Some(fid))?; // stopped meanwhile: these results mean nothing
        let before = c
            .f(fid)
            .baseline_key
            .as_ref()
            .and_then(|k| c.s.baseline.get(k))
            .cloned()
            .unwrap_or_default();
        let bad = crate::envs::new_failures(found, &before);
        if by == For::Landing
            && let Some(t) = c.fm(fid).trail.last_mut()
        {
            let mut names: Vec<String> = bad.keys().cloned().collect();
            names.sort();
            t.bad = Some(names);
        }
        Ok(bad)
    }

    /// Say on the page what is going on.
    pub(super) fn doing(&self, fid: &str, by: For, text: &str) {
        let mut c = self.lock();
        match by {
            For::Push => {
                c.fm(fid).git.doing = text.into();
                c.event(&format!("{fid}: {text}"));
            }
            For::Landing => {
                if c.f(fid).git.since.is_some() {
                    c.fm(fid).git.doing = text.into();
                }
                if c.f(fid).stage != text {
                    c.stage(fid, text);
                }
            }
        }
        c.save();
    }

    /// One answer of the agent. Waits for the usage limit, and until Claude can be reached, only where nobody is
    /// waiting for the result.
    fn hear_settler(
        &self,
        fid: &str,
        desk: &Desk,
        talk: &mut Talk,
        mut ask: String,
        by: For,
    ) -> Go<String> {
        loop {
            if by == For::Landing {
                self.gate(Some(fid))?;
            } else if self.lock().s.limit.until() > now() {
                return Err(Halt::Failed(LIMIT.into()));
            }
            let from = now();
            match self.run_settler(fid, desk, talk, &ask)? {
                Said::Done(text) => return Ok(text),
                Said::Limit if by == For::Push => return Err(Halt::Failed(LIMIT.into())),
                Said::Limit if talk.begun => ask = CONTINUE.into(),
                Said::Limit => {}
                Said::Unreachable(why) if by == For::Push => {
                    return Err(Halt::Failed(format!("{AWAY} It said: {why}")));
                }
                Said::Unreachable(why) => {
                    // the gate at the top of the loop waits
                    self.lock().unreachable(from, &why);
                    if talk.begun {
                        ask = CONTINUE.into();
                    }
                }
            }
        }
    }

    fn run_settler(&self, fid: &str, desk: &Desk, talk: &mut Talk, ask: &str) -> Go<Said> {
        let (ctx, cfg) = (&self.ctx, self.ctx.cfg().clone());
        let budget = cfg.settle_budget_usd;
        let spent = || {
            Halt::Failed(format!(
                "Settling the conflict reached its spending limit of ${budget:.2} before it was done. Try again, or raise settle_budget_usd in config.json."
            ))
        };
        if budget - talk.cost <= 0.02 {
            return Err(spent());
        }
        let work = self.read(fid, crate::state::Feature::work);
        let (allow, deny) = self.may_read();
        let settings = json!({"autoMemoryEnabled": false, "permissions": {"allow": allow, "deny": deny}, "hooks": guard_hook(&ctx.program)});
        let mut cmd = claude(&ctx.tools.claude, &cfg.opus);
        cmd.args([
            "--permission-mode",
            "auto",
            "--settings",
            &settings.to_string(),
            "--max-budget-usd",
            &format!("{:.2}", budget - talk.cost),
            "--disallowedTools",
            "Agent",
            "--add-dir",
        ])
        .arg(&work);
        for x in crate::skills::for_agents(ctx) {
            cmd.arg("--plugin-dir").arg(x);
        }
        cmd.args([
            if talk.begun {
                "--resume"
            } else {
                "--session-id"
            },
            &talk.session,
        ])
        .current_dir(&desk.dir)
        .env("AUTOBUILD_WRITABLE", &desk.dir)
        .env("AUTOBUILD_OFF_LIMITS", ctx.project.off_limits.join("\n"));
        if let Some(chrome) = os::chrome() {
            cmd.env("MIDAS_CHROME", chrome);
        }
        let mut raw = self.open_log(fid, AGENT, json!({"step": "settle"}))?;
        let key: Key = (fid.into(), AGENT.into());
        let (p, pipe) = {
            let mut c = self.lock();
            c.halted_now(Some(fid))?;
            let (p, pipe) = Proc::piped(cmd)?;
            c.procs.insert(key.clone(), p.clone());
            (p, pipe)
        };
        let (begun, from) = (Instant::now(), now());
        let timer = p.end_after(TIME);
        begin(&p, ask);
        let (mut limited, mut out, mut cost) = (false, None, talk.cost);
        let rest = follow(pipe, &mut raw, |d| {
            self.lock().reached(from, d);
            match d["type"].as_str().unwrap_or("") {
                "system" if d["subtype"] == "init" => talk.begun = true,
                "assistant" => {
                    for x in list(&d["message"], "content") {
                        let what = first(&x["input"], &["description", "file_path", "pattern"]);
                        let said = field(x, "text");
                        let line = if x["type"] == "text" { &said } else { &what };
                        if let Some(line) = line.lines().find(|x| !x.trim().is_empty()) {
                            self.lock().fm(fid).git.last = head(line.trim(), 200).into();
                        }
                    }
                }
                "rate_limit_event" => limited |= self.lock().note_limit(&d["rate_limit_info"]),
                "result" => {
                    cost = cost.max(number(d, "total_cost_usd"));
                    out = Some(d.clone());
                    p.close();
                }
                _ => {}
            }
        });
        p.wait();
        drop(timer);
        let late = (begun.elapsed() >= TIME).then_some(Ended::Late);
        let said = match out.as_ref().map_or(Some(Ended::Error), Ended::of) {
            Some(Ended::Error | Ended::Unreachable) if limited => Some(Ended::Limit),
            x => x,
        };
        let mut c = self.lock();
        if let Some(why) = why_ended(said, late, c.stopping, c.f(fid).skip.as_deref()) {
            write_end(&mut raw, AGENT, why);
        }
        c.procs.remove(&key); // after the line: main.rs waits for this
        c.fm(fid).spent += cost - talk.cost;
        talk.cost = cost;
        c.halted_now(Some(fid))?;
        let Some(d) = out else {
            if limited {
                return Ok(Said::Limit);
            }
            return Err(Halt::Failed(format!(
                "The agent that settles the conflict ended without an answer. {}",
                tail(rest.trim(), 300)
            )));
        };
        let text = field(&d, "result");
        if said == Some(Ended::Unreachable) {
            return Ok(Said::Unreachable(head(&text, 300).into()));
        }
        if field(&d, "subtype").contains("budget") {
            return Err(spent());
        }
        if !truthy(d.get("is_error")) {
            return Ok(Said::Done(text));
        }
        if limited || limit_said(&text) {
            if c.s.limit.until() < now() {
                c.s.limit.until = Some(now() + 1800.0);
            }
            return Ok(Said::Limit);
        }
        Err(Halt::Failed(format!(
            "The agent that settles the conflict could not run: {}",
            head(&text, 300)
        )))
    }
}

/// Failed checks with their first lines.
pub(super) fn few(bad: &Failures, lines: usize) -> String {
    bad.iter()
        .map(|(k, v)| format!("{k}:\n{}", v[..v.len().min(lines)].join("\n")))
        .collect::<Vec<_>>()
        .join("\n")
}
