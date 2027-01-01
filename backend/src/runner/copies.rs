//! The dependencies copied into a task's folder: removed after a merge, and copied back before the
//! next use of a task that was reopened. The two take turns. The order is always the turn first and
//! then the state lock, so never ask for the turn while holding the lock.
use std::sync::{Arc, Mutex};

use super::settle::For;
use super::{Core, Go, Runner};
use crate::process::{EnvError, Res, hold};
use crate::state::{Env, Feature};

/// The turn that removing and copying share, beside the turns of the task's agents.
const COPIES: &str = "copies";
/// The stage while they are copied.
const COPYING: &str = "copying its dependencies back";

impl Runner {
    fn copies_turn(&self, fid: &str) -> Arc<Mutex<()>> {
        let key = (fid.into(), COPIES.into());
        hold(&self.turns).entry(key).or_default().clone()
    }

    /// Removes them, unless the task was reopened in the meantime or the user's services run on it.
    pub(super) fn slim(&self, fid: &str, env: &Env) {
        let turn = self.copies_turn(fid);
        let _mine = hold(&turn);
        let may = {
            let c = self.lock();
            let done = c.s.features.get(fid).is_some_and(|f| !f.keeps_copies());
            done && c.s.active.as_deref() != Some(fid)
        };
        if may {
            self.ws.slim(env);
        }
    }

    /// The same in a thread of its own, for a caller that holds the state lock.
    pub(super) fn slim_later(self: &Arc<Self>, c: &Core, fid: &str) {
        let Some(env) = c.s.features.get(fid).and_then(|f| f.env.clone()) else {
            return;
        };
        let (me, fid) = (self.clone(), fid.to_string());
        std::thread::spawn(move || me.slim(&fid, &env));
    }

    /// Whether something has to be copied. Waits for a removal that is running.
    fn lacks(&self, fid: &str, env: &Env) -> bool {
        let turn = self.copies_turn(fid);
        let _mine = hold(&turn);
        self.read(fid, Feature::keeps_copies) && self.ws.lacks(env)
    }

    /// Copies back what is missing. A merged task stays as it is.
    pub(super) fn restore(&self, fid: &str, env: &Env) -> Res<()> {
        let turn = self.copies_turn(fid);
        let _mine = hold(&turn);
        if !self.read(fid, Feature::keeps_copies) {
            return Ok(());
        }
        self.ws.restore(env).map_err(|e| {
            EnvError(format!(
                "The dependencies could not be copied back. {}",
                e.0
            ))
        })
    }

    /// Before a push or a landing uses the folder.
    pub(super) fn restore_for(&self, fid: &str, env: &Env, by: For) -> Go<()> {
        if self.lacks(fid, env) {
            self.doing(fid, by, COPYING);
            self.restore(fid, env)?;
        }
        Ok(())
    }

    /// Before a round of building. The turn is not held while it pauses for disk space.
    pub(super) fn restore_for_round(&self, fid: &str) -> Go<()> {
        let env = self.env(fid)?;
        if self.lacks(fid, &env) {
            self.room(fid)?;
            self.stage(fid, COPYING);
            self.savable(fid)?;
            self.restore(fid, &env)?;
        }
        Ok(())
    }
}
