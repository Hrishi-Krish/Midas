//! Answering the user's questions about a task. It runs beside the building and can only read.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::agents::{begin, claude, follow};
use super::choose::Refused;
use super::{Go, Halt, Held, Runner};
use crate::panel;
use crate::process::Proc;
use crate::state::{Ask, Feature};
use crate::util::{field, head, now, number, random_hex, round, truthy, whole};

fn find<'a>(f: &'a mut Feature, id: &str) -> Option<&'a mut Ask> {
    f.asks.iter_mut().find(|x| x.id == id)
}

impl Runner {
    /// `agent` is "reader", a cheap fresh one that works from the documents and the code, or one of the task's agents:
    /// then a copy of its conversation answers, and the original never knows.
    pub(super) fn explain(
        self: &Arc<Self>,
        c: &mut Held,
        fid: &str,
        agent: &str,
        text: &str,
    ) -> Refused {
        let no = |x: &str| Some(x.to_string());
        let f = c.f(fid);
        let src = f
            .agents
            .get(agent)
            .filter(|_| agent != "reader")
            .and_then(|a| a.session.clone());
        if f.work.is_none() || !f.here() {
            return no("There is nothing to ask about yet. The task has no workspace.");
        }
        if c.asking.contains_key(fid) {
            return no("Your last question is still being answered.");
        }
        if agent != "reader" && src.is_none() {
            return no("That agent is no longer there. Ask the reader instead.");
        }
        if c.s.limit.until() > now() {
            return no("Claude usage is used up for now. Ask again after the reset.");
        }
        let last = f
            .asks
            .iter()
            .rev()
            .find(|x| x.agent == agent && x.src == src && x.round == f.round && x.state == "done")
            .cloned(); // a follow-up knows what was said
        let who = if agent == "reader" {
            "reader".into()
        } else {
            panel::title(&self.ctx.project, agent)
        };
        let x = Ask {
            id: random_hex(3),
            agent: agent.into(),
            who: who.clone(),
            q: text.into(),
            a: String::new(),
            at: now(),
            round: f.round,
            src,
            session: None,
            state: "working".into(),
            error: String::new(),
            cost: 0.0,
            total: 0.0,
            ms: 0,
            seen: false,
        };
        c.fm(fid).asks.push(x.clone());
        c.asking.insert(fid.into(), None);
        c.event(&format!("{fid}: you asked the {who} a question"));
        let (me, fid) = (self.clone(), fid.to_string());
        std::thread::spawn(move || me.answer(&fid, &x, last));
        None
    }

    fn answer(self: &Arc<Self>, fid: &str, x: &Ask, last: Option<Ask>) {
        let out = self.answered(fid, x, last);
        let mut c = self.lock();
        if let Some(Some(p)) = c.asking.remove(fid) {
            std::thread::spawn(move || p.kill()); // does nothing if it has ended
        }
        let f = c.fm(fid);
        let (mut cost, mut ok) = (0.0, false);
        if let Some(a) = find(f, &x.id) {
            if a.state == "working" {
                a.state = "failed".into();
                let why = match out {
                    Err(Halt::Failed(e)) => head(&e, 300).to_string(),
                    Ok(rest) => rest,
                    Err(_) => String::new(),
                };
                if a.error.is_empty() {
                    a.error = if why.is_empty() {
                        "No answer came. Ask again.".into()
                    } else {
                        why
                    };
                }
            } else {
                a.error.clear();
            }
            (cost, ok) = (a.cost, a.state == "done");
        }
        f.spent += cost;
        c.event(&format!(
            "{fid}: the {} {} your question",
            x.who,
            if ok { "answered" } else { "could not answer" }
        ));
    }

    /// Returns the end of what Claude printed besides its answer.
    fn answered(self: &Arc<Self>, fid: &str, x: &Ask, last: Option<Ask>) -> Go<String> {
        let f = self.read(fid, Clone::clone);
        let (env, work) = (
            f.env
                .as_ref()
                .ok_or_else(|| "the task has no workspace".to_string())?,
            f.work.clone().unwrap_or_default(),
        );
        let (ctx, cfg) = (&self.ctx, self.ctx.cfg().clone());
        let agent = f.agents.get(&x.agent);
        let mut cmd = claude(&ctx.tools.claude, agent.map_or(&cfg.sonnet, |a| &a.model));
        let (allow, deny) = self.may_read();
        let settings = json!({"permissions": {"allow": allow, "deny": deny}});
        let budget = if x.agent == "reader" {
            cfg.ask_budget_usd
        } else {
            cfg.ask_agent_budget_usd
        };
        cmd.args([
            "--tools",
            "Read,Grep,Glob",
            "--permission-mode",
            "auto",
            "--settings",
            &settings.to_string(),
            "--max-budget-usd",
            &budget.to_string(),
            "--add-dir",
            &work,
        ]);
        let session = last.as_ref().map_or(x.src.clone(), |l| l.session.clone());
        let fork = session.is_some() && last.is_none();
        match &session {
            Some(s) => cmd.args(["--resume", s]),
            None => cmd.args(["--session-id", &uuid::Uuid::new_v4().to_string()]),
        };
        if fork {
            cmd.arg("--fork-session");
        }
        cmd.current_dir(&env.ws);
        // A copy starts with the bill of the conversation it was copied from, so that part is taken off again.
        let base = if fork {
            self.count();
            self.found()
                .session(fid, x.src.as_deref().unwrap_or(""))
                .unwrap_or_else(|| json!({"cost": agent.map_or(0.0, |a| a.cost)}))
        } else {
            Value::Null
        };
        let paid = last.map_or_else(|| number(&base, "cost"), |l| l.total);
        let mut raw = self.open_log(
            fid,
            &format!("explain-{}", x.agent),
            json!({"step": "explain", "base": base}),
        )?;
        let known = if x.src.is_some() {
            "You did part of this task yourself; answer from what you remember and check the files where you are unsure."
        } else {
            "You did not work on this task. Read what you need."
        };
        let prompt = self.fill(
            "explain",
            fid,
            &[("question", x.q.clone()), ("known", known.into())],
        )?;
        let (p, pipe) = {
            let mut c = self.lock();
            if c.stopping {
                return Err(Halt::Stopped);
            }
            let (p, pipe) = Proc::piped(cmd)?;
            c.asking.insert(fid.into(), Some(p.clone()));
            (p, pipe)
        };
        let _timer = p.end_after(Duration::from_secs(600));
        begin(&p, &prompt);
        let rest = follow(pipe, &mut raw, |d| {
            let mut c = self.lock();
            match d["type"].as_str().unwrap_or("") {
                "rate_limit_event" => {
                    c.note_limit(&d["rate_limit_info"]);
                }
                "system" if d["subtype"] == "init" => {
                    if let Some(a) = find(c.fm(fid), &x.id) {
                        a.session = d["session_id"].as_str().map(String::from);
                    }
                }
                "result" => {
                    let text = field(d, "result").trim().to_string();
                    if let Some(a) = find(c.fm(fid), &x.id) {
                        a.total = number(d, "total_cost_usd");
                        a.cost = round((a.total - paid).max(0.0), 4);
                        a.ms = whole(1000.0 * (now() - a.at));
                        if !text.is_empty() && !truthy(d.get("is_error")) {
                            (a.state, a.a) = ("done".into(), head(&text, 20000).into());
                        } else if field(d, "subtype").contains("budget") {
                            a.error = "It reached its spending limit before it could answer. Ask something narrower.".into();
                        } else {
                            a.error = head(&text, 300).into();
                        }
                    }
                    p.close();
                }
                _ => {}
            }
        });
        p.wait();
        Ok(crate::util::tail(&rest, 300).into())
    }
}
