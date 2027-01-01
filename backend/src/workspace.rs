//! What the loop asks of the outside world. The real one works on the project; tests use a scripted one.
use std::sync::{Arc, Mutex};

use crate::config::{Ctx, DEV, Slot};
use crate::envs::{self, Failures, Files, Services, Stack, StartError};
use crate::os;
use crate::process::{Res, hold};
use crate::state::Env;

pub trait Workspace: Send + Sync {
    /// Makes the folder for a task's documents and returns it.
    fn new_work_item(&self, slug: &str) -> Res<String>;
    fn create(&self, fid: &str, slug: &str, base: Option<&str>) -> Res<Env>;
    fn adopt(&self, env: &mut Env) -> Res<()>;
    fn assert_untouched(&self, env: &Env) -> Res<()>;
    fn changed(&self, env: &Env, whole: bool) -> Res<Files>;
    fn discard(&self, env: &Env) -> Res<bool>;
    fn slim(&self, env: &Env);
    /// Whether copied dependencies are gone that the user's checkout still has.
    fn lacks(&self, env: &Env) -> bool;
    /// Copies them again. What is there stays as it is.
    fn restore(&self, env: &Env) -> Res<()>;
    fn commit(&self, env: &mut Env, message: &str) -> Res<()>;
    fn checks(&self, env: &Env, cancelled: &(dyn Fn() -> bool + Sync)) -> Res<Failures>;
    /// Whether what a build runs on is installed. An agent cannot repair that.
    fn ready(&self, env: &Env) -> Res<()>;
    fn stack(&self, env: &Env, slot: Slot) -> Result<Arc<dyn Services>, StartError>;
    fn ai_spend(&self, env: &Env) -> Res<f64>;
    /// A desktop alert. Each one replaces the last, so they never pile up.
    fn notify(&self, text: &str);
}

pub struct Real {
    ctx: Arc<Ctx>,
    note: Mutex<Option<String>>,
}

impl std::fmt::Debug for Real {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Real")
            .field("ctx", &self.ctx)
            .finish_non_exhaustive()
    }
}

impl Real {
    pub fn new(ctx: Arc<Ctx>) -> Arc<Real> {
        Arc::new(Real {
            ctx,
            note: Mutex::default(),
        })
    }
}

impl Workspace for Real {
    fn new_work_item(&self, slug: &str) -> Res<String> {
        let ctx = &self.ctx;
        if !ctx.project.work_item.is_empty() {
            let line = ctx.project.work_item.replace("{slug}", slug);
            return envs::named(ctx.command(&line, &ctx.root, None, DEV), &line);
        }
        let day = chrono::Local::now().format("%Y-%m-%d");
        let at = ctx.data.join("work").join(format!("{day}-{slug}"));
        for dir in ["lanes", "testing"] {
            std::fs::create_dir_all(at.join(dir))?;
        }
        Ok(at.to_string_lossy().into_owned())
    }
    fn create(&self, fid: &str, slug: &str, base: Option<&str>) -> Res<Env> {
        envs::create(&self.ctx, fid, slug, base)
    }
    fn adopt(&self, env: &mut Env) -> Res<()> {
        envs::adopt(env)
    }
    fn assert_untouched(&self, env: &Env) -> Res<()> {
        envs::assert_untouched(env)
    }
    fn changed(&self, env: &Env, whole: bool) -> Res<Files> {
        envs::changed(env, whole)
    }
    fn discard(&self, env: &Env) -> Res<bool> {
        envs::discard(&self.ctx, env)
    }
    fn slim(&self, env: &Env) {
        envs::slim(&self.ctx, env);
    }
    fn lacks(&self, env: &Env) -> bool {
        envs::lacks(&self.ctx, env)
    }
    fn restore(&self, env: &Env) -> Res<()> {
        envs::restore(&self.ctx, env)
    }
    fn commit(&self, env: &mut Env, message: &str) -> Res<()> {
        envs::commit(env, message)
    }
    fn checks(&self, env: &Env, cancelled: &(dyn Fn() -> bool + Sync)) -> Res<Failures> {
        envs::checks(&self.ctx, env, cancelled)
    }
    fn ready(&self, env: &Env) -> Res<()> {
        envs::ready(&self.ctx, env)
    }
    fn stack(&self, env: &Env, slot: Slot) -> Result<Arc<dyn Services>, StartError> {
        Ok(Arc::new(Stack::start(&self.ctx, env, slot)?))
    }
    fn ai_spend(&self, env: &Env) -> Res<f64> {
        envs::ai_spend(&self.ctx, env)
    }
    fn notify(&self, text: &str) {
        let mut note = hold(&self.note);
        *note = os::notify("Midas needs you", text, &self.ctx.icon(), note.as_deref());
    }
}
