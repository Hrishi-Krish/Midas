//! One task from its branch to its results, step by step. Everything finished is remembered, so this can start over at any time.
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Value, json};

use super::agents::Job;
use super::{Go, Halt, NO_LANES, Runner, requirements, untested};
use crate::config::TEST;
use crate::envs::{Failures, StartError, new_failures};
use crate::os;
use crate::panel;
use crate::process::hold;
use crate::state::{Env, Feature, Gate};
use crate::util::{field, first, list, merged, now, strings};

const SPEC: &str = r#""verdict": "build" | "already_done" | "blocked", "depends_on": [], "reason": "", "interpretation": "...", "features": ["..."], "screens": ["..."], "changes": [{"kind": "new" | "changed", "what": "..."}], "findings": ["..."], "reply": """#;
const TESTED: &str = r#""passed": 0, "failed": 0, "manual": 0, "failures": [{"repo": "...", "case": "...", "detail": "..."}]"#;

/// The builder that looks after each repo in this round.
type Lanes = Mutex<IndexMap<String, String>>;
type Work<'a> = Box<dyn FnOnce() -> Go<()> + Send + 'a>;

impl Runner {
    // ---- queue ----
    pub(super) fn triage(self: &Arc<Self>) -> Go<()> {
        let text = if self.ctx.project.requirements.is_empty() {
            String::new()
        } else {
            let file = self.ctx.requirements();
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?
        };
        let items = requirements(&text, &self.ctx.cfg().tiers);
        // Triage only reads, so it works from its own empty folder rather than a feature workspace.
        let (ws, queue) = (self.ctx.features.join("QUEUE"), self.ctx.data.join("queue"));
        std::fs::create_dir_all(&ws)?;
        {
            let mut c = self.lock();
            let stops = self.ctx.cfg().stops.clone();
            let t = c.s.triage.get_or_insert_with(|| {
                Feature::new("QUEUE", "Order the build queue", "", "", &stops)
            });
            let work = t
                .work
                .get_or_insert_with(|| queue.display().to_string())
                .clone();
            t.env = Some(Env {
                ws: ws.display().to_string(),
                branch: "none".into(),
                from: IndexMap::new(),
                bases: IndexMap::new(),
                start: None,
            });
            std::fs::create_dir_all(&work)?;
            let short: Vec<Value> = items
                .iter()
                .map(|[id, title, tier, _]| json!({"id": id, "tier": tier, "title": title}))
                .collect();
            std::fs::write(
                std::path::Path::new(&work).join("items.json"),
                serde_json::to_vec_pretty(&short).unwrap_or_default(),
            )?;
        }
        if items.is_empty() {
            // nothing to put in order, so no agent is needed
            let mut c = self.lock();
            c.fm("QUEUE")
                .steps
                .insert("triage".into(), json!({"status": "done"}));
            c.event("There is no list of requirements to read. Add tasks on the page");
            return Ok(());
        }
        self.lock().say("ordering the queue (Opus)");
        let out = self.step(
            "QUEUE",
            Job::opus(
                "triage",
                "triage",
                self.fill("triage", "QUEUE", &[])?,
                r#""queue": the ordered list described below,"#,
            ),
        )?;
        let find = |id: &str| items.iter().find(|i| i[0] == id);
        let mut order: IndexMap<String, Value> = IndexMap::new();
        for q in list(&out, "queue")
            .iter()
            .filter(|q| find(&field(q, "id")).is_some())
        {
            order.entry(field(q, "id")).or_insert_with(|| q.clone());
        }
        for i in &items {
            order
                .entry(i[0].clone())
                .or_insert_with(|| json!({"status": "ready"}));
        }
        let mut c = self.lock();
        let stops = self.ctx.cfg().stops.clone();
        for (id, q) in &order {
            let Some([_, title, tier, line]) = find(id).filter(|_| !c.s.features.contains_key(id))
            else {
                continue;
            };
            let mut f = Feature::new(id, title, tier, line, &stops);
            f.status = Some(field(q, "status"))
                .filter(|s| ["ready", "in_progress", "already_done"].contains(&s.as_str()))
                .unwrap_or_else(|| "ready".into());
            f.depends_on = strings(q, "depends_on")
                .into_iter()
                .filter(|d| d != id && find(d).is_some())
                .collect();
            f.note = field(q, "note");
            c.s.features.insert(id.clone(), f);
            c.s.order.push(id.clone());
        }
        c.event(&format!("Queue ready: {} features", order.len()));
        Ok(())
    }

    /// True when the brainstorm found that there is nothing to build now.
    fn judged(&self, fid: &str, spec: &Value) -> Go<bool> {
        let verdict = field(spec, "verdict");
        if !["already_done", "blocked"].contains(&verdict.as_str()) {
            return Ok(false);
        }
        let env = {
            let mut c = self.lock();
            let deps: Vec<String> = strings(spec, "depends_on")
                .into_iter()
                .filter(|d| d != fid && c.s.features.contains_key(d))
                .collect();
            let waits = deps.iter().any(|d| !c.landed(d));
            let f = c.fm(fid);
            f.note = first(spec, &["reason", "summary"]);
            f.status = if verdict == "already_done" {
                "already_done"
            } else if waits {
                // comes back by itself once those are merged
                f.depends_on.extend(deps);
                f.depends_on.sort();
                f.depends_on.dedup();
                f.steps.shift_remove("spec");
                "ready"
            } else {
                "failed"
            }
            .into();
            f.env.clone()
        };
        let gone = env
            .map(|e| self.ws.discard(&e))
            .transpose()?
            .unwrap_or(false);
        let mut c = self.lock();
        if gone {
            c.fm(fid).env = None;
        }
        c.fresh_agents(fid);
        let note = c.f(fid).note.clone();
        c.event(&format!("{fid}: {}. {note}", verdict.replace('_', " ")));
        Ok(true)
    }

    /// Wait after a step until the user approves it. True: go on. False: they asked for changes, and `change` has made them.
    /// There is no automatic yes, except to the brainstorm in auto mode. After `reply_minutes` the task is set aside, so other work can go on until they are back.
    fn checkpoint(
        &self,
        fid: &str,
        step: &str,
        change: &mut dyn FnMut(&str, usize) -> Go<()>,
    ) -> Go<bool> {
        let key = format!("{}-{step}", self.read(fid, |f| f.round));
        {
            let mut c = self.lock();
            let f = c.fm(fid);
            if f.passed.contains(&key) {
                return Ok(true);
            }
            let new = f.gate.as_ref().is_none_or(|g| g.key != key);
            if new {
                if !f.stops.iter().any(|s| s == step) {
                    return Ok(true);
                }
                if step == "brainstorm" && c.s.auto_mode.decides() {
                    c.fm(fid).passed.push(key);
                    c.event(&format!("{fid}: auto mode went on after the {step}"));
                    return Ok(true);
                }
                let f = c.fm(fid);
                let n = f
                    .passed
                    .iter()
                    .filter(|k| k.starts_with(&format!("{key}#")))
                    .count();
                f.gate = Some(Gate {
                    key: key.clone(),
                    step: step.into(),
                    since: now(),
                    answer: None,
                    text: String::new(),
                    n,
                });
                c.save();
            }
            if c.f(fid).waiting().is_some() {
                c.stage(fid, &format!("waiting for your OK after the {step}"));
                if new {
                    c.alert(&format!(
                        "{fid} {}: the {step} is done. Read the summary and approve it.",
                        c.f(fid).title
                    ));
                }
                c.report();
            }
        }
        let (answer, text, n) = loop {
            let g = self
                .read(fid, |f| f.gate.clone())
                .ok_or_else(|| "the wait for your OK was taken away".to_string())?;
            if let Some(answer) = g.answer {
                break (answer, g.text, g.n);
            }
            self.gate(Some(fid))?;
            let mut c = self.lock();
            if c.go_ahead(fid) {
                continue; // auto mode was turned on meanwhile, however long it has waited
            }
            // read again: the copy above is from before a possible sleep
            let Some(since) = c.f(fid).waiting().map(|g| g.since) else {
                continue; // answered meanwhile
            };
            if now() > since + self.ctx.cfg().reply_minutes * 60.0 {
                return Err(Halt::Parked);
            }
            drop(self.nap(c, Duration::from_secs(5)));
        };
        let ok = answer != "change";
        if !ok {
            change(&text, n)?;
        }
        let mut c = self.lock();
        let f = c.fm(fid);
        f.passed.push(if ok { key } else { format!("{key}#{n}") }); // counts the change rounds, so each has its own step name
        f.gate = None;
        c.save();
        Ok(ok)
    }

    pub(super) fn stage(&self, fid: &str, text: &str) {
        self.lock().stage(fid, text);
    }

    pub(super) fn env(&self, fid: &str) -> Go<Env> {
        self.read(fid, |f| f.env.clone())
            .ok_or_else(|| Halt::Failed("the task has no workspace".into()))
    }

    pub(super) fn untouched(&self, fid: &str) -> Go<()> {
        Ok(self.ws.assert_untouched(&self.env(fid)?)?)
    }

    /// Pauses first if the disk is too full to copy a task's dependencies.
    pub(super) fn room(&self, fid: &str) -> Go<()> {
        let free = os::free_disk(&self.ctx.data).map_or(f64::MAX, |x| x as f64);
        if free < self.ctx.cfg().min_free_disk_gb * 1e9 {
            self.lock().pause(
                "Low disk space. Merge finished features or free some space, then press Resume.",
                false,
            );
            self.gate(Some(fid))?;
        }
        Ok(())
    }

    fn set_up(&self, fid: &str) -> Go<()> {
        self.room(fid)?;
        self.stage(fid, "setting up its branch and dependencies");
        self.savable(fid)?;
        let (slug, work) = self.read(fid, |f| (f.slug.clone(), f.work.clone()));
        let out = work.map_or_else(|| self.ws.new_work_item(&slug), Ok)?;
        let work = out.trim().lines().last().unwrap_or("").to_string();
        let base = {
            let mut c = self.lock();
            let dep = c
                .f(fid)
                .depends_on
                .iter()
                .filter_map(|d| c.s.features.get(d))
                .find(|d| d.is(&["built", "approved"]));
            let base = dep.and_then(|d| d.env.as_ref()).map(|e| e.branch.clone());
            let f = c.fm(fid);
            (f.work, f.base) = (Some(work), base.clone());
            base
        };
        let env = self.ws.create(fid, &slug, base.as_deref())?;
        let mut c = self.lock();
        c.fm(fid).env = Some(env);
        c.save();
        Ok(())
    }

    pub(super) fn build(self: &Arc<Self>, fid: &str) -> Go<()> {
        let r = {
            let mut c = self.lock();
            let f = c.fm(fid);
            f.status = "building".into();
            f.now = false;
            f.round
        };
        if self.read(fid, |f| f.env.is_none()) {
            self.set_up(fid)?;
        } else {
            self.restore_for_round(fid)?;
        }
        let work = self.read(fid, |f| f.work.clone()).unwrap_or_default();
        let mine = |step: &str| self.read(fid, |f| f.mark(step).is_some()); // the user did it, so it is passed over
        if r == 0 && !mine("brainstorm") && !self.brainstorm(fid, &work)? {
            return Ok(());
        }
        let plan = format!("plan-{r}");
        if !mine("plan") {
            self.stage(fid, "plan (Opus)");
        }
        let (base, waves_field) = (self.ctx.project.base(), self.waves());
        let note = self.read(fid, |f| {
            f.feedback.last().filter(|_| r > 0).map_or(String::new(), |x| {
                format!("This feature was already built (see the earlier plan and `git diff {base}`). The user now asks for this change; update the documents and plan only what is needed:\n{x}")
            })
        });
        self.step(
            fid,
            Job::opus(
                &plan,
                "planner",
                self.fill("plan", fid, &[("note", note)])?,
                &waves_field,
            ),
        )?;
        let mut replan = |text: &str, n: usize| {
            self.stage(fid, "changing the plan (Opus)");
            let ask = format!(
                "The user read the plan and replies below. Answer questions in `reply`, and change plan.md where they ask for it. Then give the full list of waves again.\n\n{text}"
            );
            let out = self.step(
                fid,
                Job::opus(&format!("{plan}-{}", n + 1), "planner", ask, &waves_field),
            )?;
            self.lock().fm(fid).steps.insert(plan.clone(), out);
            Ok(())
        };
        while !self.checkpoint(fid, "plan", &mut replan)? {}
        let waves = self.read(fid, |f| panel::waves(&self.ctx.project, f.plan(r)));
        if waves.iter().all(Vec::is_empty) && !mine("build") {
            let mut c = self.lock();
            if r > 0 && c.f(fid).result.is_some() {
                c.unchanged(fid);
                return Ok(());
            }
            return Err(Halt::Failed(NO_LANES.into()));
        }
        self.baseline(fid, r, mine("build"))?;
        let lanes: Lanes = Mutex::default();
        for (i, wave) in waves.iter().enumerate() {
            if !mine("build") {
                let round = if r > 0 {
                    format!("-r{r}")
                } else {
                    String::new()
                };
                self.stage(
                    fid,
                    &format!(
                        "building (Sonnet): {}",
                        wave.iter()
                            .map(|(lane, _)| format!("{lane}{round}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
            }
            let mut jobs: Vec<Work> = vec![];
            for (lane, repo) in wave {
                let name = panel::builder(&self.ctx.project, lane, repo, r);
                hold(&lanes).insert(repo.clone(), name.clone());
                jobs.push(Box::new(move || {
                    let prompt = self.fill(
                        "build",
                        fid,
                        &[
                            ("lane", lane.clone()),
                            ("repo", repo.clone()),
                            ("checks", self.checks_after(fid, repo)),
                        ],
                    )?;
                    self.step(
                        fid,
                        Job::builder(format!("build-{r}-{i}-{name}"), name, prompt),
                    )
                    .map(drop)
                }));
            }
            if !mine("build") {
                parallel(jobs)?;
                self.untouched(fid)?;
            }
        }
        while !self.checkpoint(fid, "build", &mut |text, n| {
            self.everyone(fid, &lanes, &format!("{r}-change-{n}"), text)
        })? {}
        let skip = |step: &str| {
            self.read(fid, |f| {
                f.skips.iter().any(|x| x == step) || f.mark(step).is_some()
            })
        };
        if !mine("checks") {
            let inputs: Vec<(String, String)> = self.read(fid, |f| {
                f.inputs
                    .iter()
                    .filter(|x| x.before == "checks" && x.round == r)
                    .map(|x| (x.id.clone(), x.text.clone()))
                    .collect()
            });
            for (id, text) in inputs {
                self.everyone(fid, &lanes, &format!("{r}-input-{id}"), &text)?;
                let mut names: Vec<String> = hold(&lanes).values().cloned().collect();
                names.sort();
                self.lock()
                    .fm(fid)
                    .inputs
                    .iter_mut()
                    .filter(|x| x.id == id)
                    .for_each(|x| x.to.clone_from(&names));
            }
        }
        let skipped = skip("checks");
        let check = |tag: String| {
            if skipped {
                Ok(Failures::new())
            } else {
                self.check_and_fix(fid, &lanes, &tag)
            }
        };
        let mut left = check(format!("{r}-build"))?;
        while !self.checkpoint(fid, "checks", &mut |text, n| {
            self.everyone(fid, &lanes, &format!("{r}-change-late-{n}"), text)
        })? {
            left = check(format!(
                "{r}-build-again{}",
                self.read(fid, |f| f.passed.len())
            ))?;
        }
        let (fixed, tested) = if skip("test") {
            (false, self.read(fid, untested))
        } else {
            self.test(fid, &lanes, r)?
        };
        if fixed {
            left = check(format!("{r}-end"))?;
        }
        self.untouched(fid)?;
        let files = self.ws.changed(&self.env(fid)?, true)?;
        self.lock().finish(fid, &left, &tested, &files)
    }

    /// The planner's extra field, with this project's names in it.
    fn waves(&self) -> String {
        let p = &self.ctx.project;
        let one = |r: &crate::project::Repo| json!({"lane": format!("{}-1", r.id), "repo": r.key});
        let wave: Vec<Value> = p.repos.iter().take(2).map(one).collect();
        format!(r#""waves": {}, "reply": """#, json!([wave]))
    }

    /// False: there is nothing to build now.
    fn brainstorm(self: &Arc<Self>, fid: &str, work: &str) -> Go<bool> {
        self.stage(fid, "brainstorm (Opus)");
        let spec = self.step(
            fid,
            Job::opus("spec", "brainstorm", self.fill("spec", fid, &[])?, SPEC),
        )?;
        let mut respec = |text: &str, n: usize| {
            self.stage(fid, "reworking the brainstorm (Opus)");
            let ask = format!(
                "The user read your summary and replies below. Where they ask something, answer it in `reply`. Where they want something changed, update `{work}/brief.md` and `decisions.md` and the summary fields to match. Then they decide again.\n\n{text}"
            );
            let out = self.step(
                fid,
                Job::opus(&format!("spec-{}", n + 1), "brainstorm", ask, SPEC),
            )?;
            self.lock().fm(fid).steps.insert("spec".into(), out);
            Ok(())
        };
        loop {
            let now = self
                .read(fid, |f| f.steps.get("spec").cloned())
                .unwrap_or_else(|| spec.clone());
            if self.judged(fid, &now)? {
                return Ok(false);
            }
            if self.checkpoint(fid, "brainstorm", &mut respec)? {
                return Ok(true);
            }
        }
    }

    /// Check the untouched code once per starting point, so that old failures are not counted against a task.
    fn baseline(&self, fid: &str, r: usize, built: bool) -> Go<()> {
        let env = self.env(fid)?;
        let key = {
            let mut c = self.lock();
            let key = c
                .fm(fid)
                .baseline_key
                .get_or_insert_with(|| {
                    let all: Vec<String> = env.bases.keys().map(|x| env.start(x)).collect();
                    all.join("|")
                })
                .clone();
            if c.s.baseline.contains_key(&key) || r > 0 || built {
                return Ok(());
            }
            key
        };
        if self.ws.changed(&env, true)?.values().any(|x| !x.is_empty()) {
            return Ok(());
        }
        self.stage(fid, "checking the untouched code first, for comparison");
        self.savable(fid)?;
        let already = self.ws.checks(&env, &|| self.cancelled(fid))?;
        self.gate(Some(fid))?;
        let mut c = self.lock();
        if !already.is_empty() {
            let all: Vec<String> = already
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{k} ({})",
                        v.first().map_or("", |x| crate::util::head(x, 120))
                    )
                })
                .collect();
            c.event(&format!(
                "Already failing before this task, so not counted against this feature: {}",
                all.join("; ")
            ));
        }
        c.s.baseline.insert(key, already);
        c.save();
        Ok(())
    }

    fn fix(
        self: &Arc<Self>,
        fid: &str,
        lanes: &Lanes,
        key: &str,
        repo: &str,
        text: &str,
    ) -> Go<()> {
        let name = hold(lanes)
            .entry(repo.into())
            .or_insert_with(|| format!("{}-fix", self.ctx.project.id(repo)))
            .clone(); // the plan may not have touched this repo
        let work = self.read(fid, |f| f.work.clone()).unwrap_or_default();
        let prompt = format!(
            "Fix these problems in `{repo}` (plan: `{work}/plan.md`). Fix causes; do not weaken tests or checks.\n\n{text}"
        );
        self.step(fid, Job::builder(format!("fix-{key}-{repo}"), name, prompt))
            .map(drop)
    }

    /// Hand the user's words to the builders of every repo.
    fn everyone(self: &Arc<Self>, fid: &str, lanes: &Lanes, key: &str, text: &str) -> Go<()> {
        let (names, mut repos): (Vec<String>, Vec<String>) = hold(lanes)
            .iter()
            .map(|(k, v)| (v.clone(), k.clone()))
            .unzip();
        self.stage(
            fid,
            &format!(
                "adding your input: {}",
                if names.is_empty() {
                    "every repo".into()
                } else {
                    names.join(", ")
                }
            ),
        );
        if repos.is_empty() {
            repos = self.ctx.project.keys();
        }
        let text = format!(
            "The user asks for this. If nothing in it concerns this repo, change nothing and say so.\n{text}"
        );
        let text = &text;
        parallel(
            repos
                .into_iter()
                .map(|repo| Box::new(move || self.fix(fid, lanes, key, &repo, text)) as Work)
                .collect(),
        )?;
        self.untouched(fid)
    }

    fn check_and_fix(self: &Arc<Self>, fid: &str, lanes: &Lanes, tag: &str) -> Go<Failures> {
        let env = self.env(fid)?;
        let rounds = self.ctx.cfg().fix_rounds;
        let mut n = 0;
        loop {
            self.stage(fid, "running lint, tests and builds (no AI)");
            self.savable(fid)?;
            let now = self.ws.checks(&env, &|| self.cancelled(fid))?;
            let bad = {
                let mut c = self.lock();
                let before = c
                    .f(fid)
                    .baseline_key
                    .as_ref()
                    .and_then(|k| c.s.baseline.get(k))
                    .cloned()
                    .unwrap_or_default();
                let bad = new_failures(now, &before);
                let mut names: Vec<String> = bad.keys().cloned().collect();
                names.sort();
                if let Some(t) = c.fm(fid).trail.last_mut() {
                    t.bad = Some(names);
                }
                bad
            };
            self.gate(Some(fid))?; // stopped or skipped meanwhile: these results mean nothing
            if bad.is_empty() || n == rounds {
                return Ok(bad);
            }
            self.stage(
                fid,
                &format!(
                    "fixing: {}",
                    bad.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
            );
            let mut jobs: Vec<Work> = vec![];
            for repo in &self.ctx.project.repos {
                let (repo, side) = (&*repo.key, repo.side());
                let mine: Vec<String> = bad
                    .iter()
                    .filter(|(k, _)| k.starts_with(&side))
                    .map(|(k, v)| format!("### {k}\n{}", v[..v.len().min(40)].join("\n")))
                    .collect();
                if !mine.is_empty() {
                    jobs.push(Box::new(move || {
                        self.fix(fid, lanes, &format!("{tag}-{n}"), repo, &mine.join("\n\n"))
                    }));
                }
            }
            parallel(jobs)?;
            self.untouched(fid)?;
            n += 1;
        }
    }

    /// Local testing by Sonnet. The budget covers Claude and the project's own AI calls together. Returns whether code was changed, and the results.
    fn test(self: &Arc<Self>, fid: &str, lanes: &Lanes, r: usize) -> Go<(bool, Value)> {
        let (total, share, rounds) = {
            let cfg = self.ctx.cfg();
            (
                cfg.test_budget_usd,
                cfg.test_budget_usd * cfg.test_budget_claude_share,
                cfg.fix_rounds,
            )
        };
        let name = if r > 0 {
            format!("tester-r{r}")
        } else {
            "tester".into()
        };
        // Aim a little under the cap: a turn that has begun can finish slightly over.
        let (left, spent) = self.read(fid, |f| {
            (
                share * 0.9
                    - f.test_spent
                    - (f.tester_cost() - f.agents.get(&name).map_or(0.0, |a| a.cost)),
                f.app_spend,
            )
        });
        if left < 0.15 || spent >= total - share {
            return Ok((
                false,
                json!({"incomplete": format!("the ${total:.2} testing budget for this feature was already used; test this change by hand")}),
            ));
        }
        let env = self.env(fid)?;
        let project = &self.ctx.project;
        // when the services do not start, their first repo is the likeliest reason
        let first = project
            .services
            .iter()
            .map(|s| &*s.repo)
            .find(|x| !x.is_empty())
            .or_else(|| project.repos.first().map(|r| &*r.key))
            .unwrap_or("");
        // after a restart, fixes from before it still have to be checked
        let mut fixed = self.read(fid, |f| {
            f.steps.keys().chain(f.pending.keys()).any(|k| {
                ["start", "test"]
                    .iter()
                    .any(|x| k.starts_with(&format!("fix-{r}-{x}-")))
            })
        });
        let mut n = 0;
        loop {
            self.stage(fid, "testing locally (Sonnet)");
            self.savable(fid)?;
            self.ws.ready(&env)?;
            let stack = match self.ws.stack(&env, TEST) {
                Ok(s) => s,
                // Not the code's fault, so no agent is paid to look at it.
                Err(StartError::Taken(held)) => {
                    self.savable(fid)?; // stopped or skipped during the wait: then it does not end as built
                    return Ok((fixed, json!({"incomplete": not_started(&held, fixed)})));
                }
                Err(StartError::Failed(e)) => {
                    if n == rounds {
                        return Ok((fixed, json!({"incomplete": crate::util::brief(&e.0, 500)})));
                    }
                    self.fix(fid, lanes, &format!("{r}-start-{n}"), first, &e.0)?;
                    fixed = true;
                    n += 1;
                    continue;
                }
            };
            self.lock().stack = Some(stack.clone());
            let (done, ended) = mpsc::channel::<()>();
            let watch = {
                let (me, fid, name, env) =
                    (self.clone(), fid.to_string(), name.clone(), env.clone());
                std::thread::spawn(move || me.watch_spend(&fid, &name, &env, total - share, &ended))
            };
            let step = format!("test-{r}-{n}");
            let out = (|| {
                let prompt = if n == 0 {
                    let places: Vec<String> = stack
                        .places()
                        .iter()
                        .map(|(k, v)| format!("- {k}: {v}"))
                        .collect();
                    let ai = total - share - self.read(fid, |f| f.app_spend);
                    let values = [
                        ("budget", format!("{left:.2}")),
                        ("ai", format!("{ai:.2}")),
                        (
                            "places",
                            if places.is_empty() {
                                "No services are set up for this project. Start what you need yourself, as its README says, and end it when you are done.".into()
                            } else {
                                format!("These run now:\n{}", places.join("\n"))
                            },
                        ),
                    ];
                    self.fill("test", fid, &values)?
                } else {
                    "The failures were worked on. Run the failed cases again, update test_cases.md, and report the totals for all cases.".into()
                };
                self.step(
                    fid,
                    Job {
                        key: step.clone(),
                        agent: name.clone(),
                        opus: false,
                        prompt,
                        fields: TESTED,
                        budget: Some(left),
                        decided: false,
                    },
                )
            })();
            drop(done);
            let _ = watch.join();
            stack.stop();
            self.lock().stack = None;
            let out = match out {
                Err(Halt::Budget) => {
                    let mut c = self.lock();
                    let f = c.fm(fid);
                    f.pending.shift_remove(&step);
                    // keep whatever it had already reported
                    let kept = std::fs::read(f.work().join(format!("out/{name}.json")))
                        .ok()
                        .and_then(|x| serde_json::from_slice::<Value>(&x).ok())
                        .filter(Value::is_object);
                    return Ok((
                        fixed,
                        merged(
                            kept.unwrap_or_else(|| json!({})),
                            json!({"incomplete": format!("stopped at the ${total:.2} testing budget")}),
                        ),
                    ));
                }
                x => x?,
            };
            let fails: Vec<&Value> = list(&out, "failures")
                .iter()
                .filter(|x| project.has(&field(x, "repo")))
                .collect();
            if fails.is_empty() || n == rounds {
                return Ok((fixed, out));
            }
            self.stage(fid, &format!("fixing {} failed test case(s)", fails.len()));
            for repo in project.repos.iter().map(|r| &*r.key) {
                let mine: Vec<String> = fails
                    .iter()
                    .filter(|x| x["repo"] == repo)
                    .map(|x| format!("- {}: {}", field(x, "case"), field(x, "detail")))
                    .collect();
                if !mine.is_empty() {
                    self.fix(fid, lanes, &format!("{r}-test-{n}"), repo, &mine.join("\n"))?;
                    fixed = true;
                }
            }
            n += 1;
        }
    }

    /// Turns the test services off when the project's own AI calls have used their part.
    fn watch_spend(&self, fid: &str, name: &str, env: &Env, cap: f64, ended: &mpsc::Receiver<()>) {
        let run = || -> Result<(), crate::process::EnvError> {
            let start = self.ws.ai_spend(env)? - self.read(fid, |f| f.app_spend);
            loop {
                let over = ended.recv_timeout(Duration::from_secs(15))
                    != Err(mpsc::RecvTimeoutError::Timeout);
                let spent = self.ws.ai_spend(env)? - start;
                let mut c = self.lock();
                c.fm(fid).app_spend = spent;
                if over {
                    return Ok(());
                }
                if spent > cap {
                    let stack = c.stack.clone();
                    drop(c);
                    if let Some(s) = stack {
                        s.stop();
                    }
                    let mut c = self.lock();
                    c.send(&(fid.into(), name.into()), "The project's AI allowance for testing is used up, so the test services are now off. Finish test_cases.md and the result file with what you have.");
                    c.event(&format!("{fid}: test AI allowance used (${spent:.2})"));
                    return Ok(());
                }
            }
        };
        if let Err(e) = run() {
            self.lock().event(&format!(
                "{fid}: could not read test AI spend ({})",
                crate::util::head(&e.0, 100)
            ));
        }
    }
}

/// Do these at the same time. Being stopped wins over ordinary failures.
fn parallel(jobs: Vec<Work>) -> Go<()> {
    let mut errs: Vec<Halt> = std::thread::scope(|s| {
        let all: Vec<_> = jobs.into_iter().map(|j| s.spawn(j)).collect();
        all.into_iter()
            .filter_map(|t| {
                t.join()
                    .unwrap_or_else(|p| Err(Halt::Failed(super::panicked(&*p))))
                    .err()
            })
            .collect()
    });
    errs.sort_by_key(|e| match e {
        Halt::Stopped => 0,
        Halt::Skipped => 1,
        _ => 2,
    });
    errs.into_iter().next().map_or(Ok(()), Err)
}

/// Why the test build did not start when other programs use its ports. The page and the report add the capital and the full stop.
fn not_started(held: &[(String, u16)], fixed: bool) -> String {
    let mut all: Vec<String> = held
        .iter()
        .map(|(name, port)| format!("{port} ({name})"))
        .collect();
    let last = all.pop().unwrap_or_default();
    let (ports, close) = if all.is_empty() {
        (
            format!("port {last} is in use by another program"),
            "Close that program, or stop Try it if that uses the port",
        )
    } else {
        (
            format!(
                "ports {} and {last} are in use by other programs",
                all.join(", ")
            ),
            "Close those programs, or stop Try it if that uses one of the ports",
        )
    };
    let untested = if fixed {
        " and the latest fixes were not tested"
    } else {
        ""
    };
    format!(
        "{ports}, so the test build could not start{untested}. {close}, then choose \"Do this step again\" under Test on the task's page"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(all: &[(&str, u16)]) -> Vec<(String, u16)> {
        all.iter().map(|(n, p)| ((*n).to_string(), *p)).collect()
    }

    #[test]
    fn one_taken_port_is_named_with_what_to_do() {
        assert_eq!(
            not_started(&held(&[("Web", 3100)]), false),
            "port 3100 (Web) is in use by another program, so the test build could not start. Close that program, or stop Try it if that uses the port, then choose \"Do this step again\" under Test on the task's page"
        );
    }

    #[test]
    fn every_taken_port_is_named() {
        assert_eq!(
            not_started(&held(&[("Api", 8100), ("Web", 3100)]), false),
            "ports 8100 (Api) and 3100 (Web) are in use by other programs, so the test build could not start. Close those programs, or stop Try it if that uses one of the ports, then choose \"Do this step again\" under Test on the task's page"
        );
        let three = not_started(&held(&[("A", 1), ("B", 2), ("C", 3)]), false);
        assert!(
            three.starts_with("ports 1 (A), 2 (B) and 3 (C) are"),
            "{three}"
        );
    }

    #[test]
    fn after_a_fix_it_says_the_fixes_were_not_tested() {
        let said = not_started(&held(&[("Web", 3100)]), true);
        assert!(
            said.contains("could not start and the latest fixes were not tested. Close"),
            "{said}"
        );
    }
}
