//! Skills and plugins from the page. Claude writes a draft in a folder of its own; nothing is used until the user applies it.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::{fs, thread};

use serde_json::{Value, json};

use super::agents::{begin, claude, follow, guard_hook, open_log_in};
use super::choose::Refused;
use super::{Go, Halt, Held, Runner};
use crate::os;
use crate::process::{Proc, Res};
use crate::saving;
use crate::skills::{self, Kind, Place};
use crate::state::{Craft, Wish};
use crate::util::{field, fill, head, now, number, round, tail, truthy};

/// Its process in `Core::asking`. No task has such an id.
const KEY: &str = "skill";
const BUSY: &str = "Claude is still writing. Wait for it, or stop it first.";

impl Runner {
    /// What the page can do with skills and plugins. Returns the reason if it is not possible.
    pub fn skill_action(self: &Arc<Self>, d: &Value) -> Refused {
        self.skill_act(d).unwrap_or_else(|e| Some(e.0))
    }

    fn skill_act(self: &Arc<Self>, d: &Value) -> Res<Refused> {
        let ctx = &self.ctx;
        let (name, text) = (field(d, "name"), field(d, "text"));
        let place = || Place::parse(&field(d, "place"));
        let said = match field(d, "action").as_str() {
            "skill-new" => {
                let kind = Kind::parse(&field(d, "kind"))?;
                skills::create(ctx, place()?, kind, &name, field(d, "about").trim())?;
                format!("The {} {name} was made by you", kind.word())
            }
            "skill-save" => {
                let (path, seen) = (field(d, "path"), field(d, "print"));
                skills::save(ctx, place()?, &name, &path, &text, &seen)?;
                return Ok(None);
            }
            "skill-drop" => {
                skills::drop_file(ctx, place()?, &name, &field(d, "path"))?;
                return Ok(None);
            }
            "skill-delete" => {
                skills::remove(ctx, place()?, &name)?;
                format!("{name} was deleted by you. A copy is kept")
            }
            "skill-copy" => {
                skills::copy(ctx, place()?, &name, Place::parse(&field(d, "to"))?)?;
                format!("{name} was copied by you")
            }
            "skill-write" => return self.start_craft(d, place()?, name, text.trim()),
            "skill-more" => return Ok(self.more_craft(text.trim())),
            "skill-cancel" => {
                let mut c = self.lock();
                let Some(p) = c.asking.get(KEY).cloned().flatten() else {
                    return Ok(Some("Nothing is being written right now.".into()));
                };
                if let Some(x) = c.s.craft.as_mut().and_then(|x| x.wishes.last_mut()) {
                    x.error = "You stopped it.".into();
                }
                thread::spawn(move || p.kill());
                return Ok(None);
            }
            "skill-discard" => {
                let mut c = self.lock();
                if c.s.craft.as_ref().is_some_and(Craft::working) {
                    return Ok(Some(BUSY.into()));
                }
                self.clear_craft(&mut c)?;
                return Ok(None);
            }
            "skill-apply" => {
                let mut c = self.lock();
                if let Some(why) = self.apply_craft(&mut c, truthy(d.get("force")))? {
                    return Ok(Some(why));
                }
                format!("{name} was put in place by you")
            }
            _ => return Ok(Some("That is not possible right now.".into())),
        };
        let mut c = self.lock();
        c.event(&said);
        c.save();
        Ok(None)
    }

    fn craft_dir(&self, which: &str) -> PathBuf {
        self.ctx.data.join("skills").join(which)
    }

    /// Removes the draft's folders. The log stays: the costs are counted from it.
    fn clear_craft(&self, c: &mut Held) -> Res<()> {
        for x in ["was", "now"] {
            match fs::remove_dir_all(self.craft_dir(x)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        c.s.craft = None;
        c.save();
        Ok(())
    }

    fn start_craft(
        self: &Arc<Self>,
        d: &Value,
        place: Place,
        name: String,
        text: &str,
    ) -> Res<Refused> {
        if text.is_empty() {
            return Ok(Some("Say what Claude should write.".into()));
        }
        let new = truthy(d.get("new"));
        let (kind, from) = if new {
            skills::new_name(&name)?;
            if place.dir(&self.ctx).join(&name).exists() {
                return Ok(Some("There is already one with this name.".into()));
            }
            (Kind::parse(&field(d, "kind"))?, None)
        } else {
            let at = skills::find(&self.ctx, place, &name)?;
            (Kind::of(&at), Some(at))
        };
        let mut c = self.lock();
        if c.s.craft.is_some() {
            return Ok(Some(
                "There is already a draft. Apply it or discard it first.".into(),
            ));
        }
        if let Some(why) = limited(&c) {
            return Ok(Some(why));
        }
        self.clear_craft(&mut c)?;
        for x in ["was", "now"] {
            let to = self.craft_dir(x).join(&name);
            fs::create_dir_all(&to)?;
            if let Some(from) = &from {
                skills::copy_files(from, &to)?;
            }
        }
        c.s.craft = Some(Craft::new(place, kind, name, new));
        self.write_craft(&mut c, text);
        Ok(None)
    }

    fn more_craft(self: &Arc<Self>, text: &str) -> Refused {
        let mut c = self.lock();
        match &c.s.craft {
            _ if text.is_empty() => return Some("Say what should change.".into()),
            None => return Some("There is no draft any more.".into()),
            Some(x) if x.working() => return Some(BUSY.into()),
            Some(_) => {}
        }
        let why = limited(&c);
        if why.is_none() {
            self.write_craft(&mut c, text);
        }
        why
    }

    fn apply_craft(&self, c: &mut Held, force: bool) -> Res<Refused> {
        let Some(x) = &c.s.craft else {
            return Ok(Some("There is no draft any more.".into()));
        };
        if x.working() {
            return Ok(Some(BUSY.into()));
        }
        let (was, new) = (
            self.craft_dir("was").join(&x.name),
            self.craft_dir("now").join(&x.name),
        );
        let at = x.place.dir(&self.ctx).join(&x.name);
        if !skills::is_one(&new) || Kind::of(&new) != x.kind {
            return Ok(Some(format!(
                "The draft is not a whole {} yet. Ask Claude to finish it.",
                x.kind.word()
            )));
        }
        if x.new && at.exists() {
            return Ok(Some("There is already one with this name.".into()));
        }
        if !x.new && !force && (!at.exists() || skills::prints(&at)? != skills::prints(&was)?) {
            return Ok(Some(
                "It changed on disk since Claude began. Applying the draft replaces those changes."
                    .into(),
            ));
        }
        skills::replace(&self.ctx, x.place, &x.name, &new)?;
        self.clear_craft(c)?;
        Ok(None)
    }

    /// The draft with its changes, for the page.
    pub fn craft(&self) -> Value {
        let Some(x) = self.lock().s.craft.clone() else {
            return Value::Null;
        };
        let (was, new) = (
            self.craft_dir("was").join(&x.name),
            self.craft_dir("now").join(&x.name),
        );
        let mut out = json!(x);
        if !x.working() {
            let (bad, runs) = skills::judge(&new, &x.name, x.kind);
            (out["bad"], out["runs"]) = (json!(bad), json!(runs));
            match saving::between(&was, &new) {
                Ok(rows) => out["files"] = json!(rows),
                Err(e) => out["error"] = json!(tail(&e.0, 300)),
            }
        }
        out
    }

    /// Lets Claude go on with the draft, in a thread of its own.
    fn write_craft(self: &Arc<Self>, c: &mut Held, text: &str) {
        let Some(x) = c.s.craft.as_mut() else { return };
        x.state = "working".into();
        x.wishes.push(Wish {
            text: text.into(),
            at: now(),
            ..Wish::default()
        });
        let (me, x) = (self.clone(), x.clone());
        c.save();
        thread::spawn(move || {
            let why = match me.run_craft(&x) {
                Err(Halt::Failed(e)) => e,
                Err(_) => "Midas was closed before it was done.".into(),
                Ok(rest) => rest,
            };
            let mut c = me.lock();
            if let Some(Some(p)) = c.asking.remove(KEY) {
                thread::spawn(move || p.kill()); // does nothing if it has ended
            }
            let Some(x) = c.s.craft.as_mut() else { return };
            let ok = x.wishes.last_mut().is_none_or(|w| {
                if w.reply.is_empty() && w.error.is_empty() {
                    w.error = if why.trim().is_empty() {
                        "Claude ended without an answer. Ask again.".into()
                    } else {
                        head(why.trim(), 300).into()
                    };
                }
                w.error.is_empty()
            });
            x.state = if ok { "done" } else { "failed" }.into();
            let said = format!(
                "Claude {} the {} {}",
                if ok {
                    "wrote a draft of"
                } else {
                    "could not finish"
                },
                x.kind.word(),
                x.name
            );
            c.event(&said);
            c.save();
        });
    }

    /// Returns the end of what Claude printed besides its answer.
    fn run_craft(&self, x: &Craft) -> Go<String> {
        let (ctx, cfg) = (&self.ctx, self.ctx.cfg().clone());
        let at = self.craft_dir("now").join(&x.name);
        let wish = x.wishes.last().map_or("", |w| &w.text);
        let prompt = if x.session.is_some() {
            wish.into()
        } else {
            self.craft_prompt(x, wish)?
        };
        let (mut allow, deny) = self.may_read();
        allow.push(format!("Edit(/{}/**)", os::rule_path(&at)));
        let settings = json!({"autoMemoryEnabled": false, "permissions": {"allow": allow, "deny": deny}, "hooks": guard_hook(&ctx.program)});
        let mut cmd = claude(&ctx.tools.claude, &cfg.opus);
        cmd.args([
            "--tools",
            "Read,Write,Edit,Glob,Grep",
            "--permission-mode",
            "acceptEdits",
            "--settings",
            &settings.to_string(),
            "--max-budget-usd",
            &cfg.skill_budget_usd.to_string(),
        ]);
        match &x.session {
            Some(s) => cmd.args(["--resume", s]),
            None => cmd.args(["--session-id", &uuid::Uuid::new_v4().to_string()]),
        };
        cmd.current_dir(&at)
            .env("AUTOBUILD_WRITABLE", &at)
            .env("AUTOBUILD_OFF_LIMITS", "");
        let mut raw = open_log_in(
            &self.ctx.data.join("skills"),
            "writer",
            json!({"step": "skill"}),
        )?;
        let (p, pipe) = {
            let mut c = self.lock();
            if c.stopping {
                return Err(Halt::Stopped);
            }
            let (p, pipe) = Proc::piped(cmd)?;
            c.asking.insert(KEY.into(), Some(p.clone()));
            (p, pipe)
        };
        let _timer = p.end_after(Duration::from_secs(1200));
        begin(&p, &prompt);
        let rest = follow(pipe, &mut raw, |d| {
            let mut c = self.lock();
            match d["type"].as_str().unwrap_or("") {
                "rate_limit_event" => {
                    c.note_limit(&d["rate_limit_info"]);
                }
                "system" if d["subtype"] == "init" => {
                    if let Some(x) = c.s.craft.as_mut() {
                        x.session = d["session_id"].as_str().map(String::from);
                    }
                }
                "result" => {
                    if let Some(x) = c.s.craft.as_mut() {
                        noted(x, d, cfg.skill_budget_usd);
                    }
                    p.close();
                }
                _ => {}
            }
        });
        p.wait();
        Ok(tail(&rest, 300).into())
    }

    fn craft_prompt(&self, x: &Craft, wish: &str) -> Result<String, String> {
        let ctx = &self.ctx;
        let place = match x.place {
            Place::Project => {
                "It is for this project: people who use Claude Code in it, and the agents that build its tasks."
            }
            Place::Personal => {
                "It is for the user's own Claude Code, in every project. It must not depend on this one unless the request says so."
            }
        };
        let now = if x.new {
            "It is empty: write everything."
        } else {
            "It holds the files as they are now. Read them first."
        };
        let values = [
            ("kind", x.kind.word().to_string()),
            ("name", ctx.project.name.clone()),
            ("root", ctx.root.display().to_string()),
            (
                "at",
                self.craft_dir("now").join(&x.name).display().to_string(),
            ),
            ("place", place.into()),
            ("now", now.into()),
            ("request", wish.into()),
        ];
        fill(&ctx.prompt("skill"), &values).map_err(|e| format!("prompts/skill.md: {e}"))
    }
}

/// Writes down Claude's answer and what it cost. The session's bill runs on, so what was paid before is taken off.
fn noted(x: &mut Craft, d: &Value, budget: f64) {
    let total = number(d, "total_cost_usd");
    let cost = round((total - x.total).max(0.0), 4);
    x.total = x.total.max(total);
    let Some(w) = x.wishes.last_mut() else { return };
    w.cost = cost;
    let text = field(d, "result").trim().to_string();
    if field(d, "subtype").contains("budget") {
        w.error = format!(
            "It reached its limit of ${budget:.2} before it was done. Ask it to go on, or ask for less."
        );
    } else if truthy(d.get("is_error")) {
        w.error = head(&text, 300).into();
    } else {
        w.reply = head(&text, 5000).into();
    }
}

fn limited(c: &Held) -> Refused {
    (c.s.limit.until() > now())
        .then(|| "Claude usage is used up for now. Try again after the reset.".into())
}
