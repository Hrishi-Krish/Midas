//! Items written into the requirements list after the first run: what is not a task yet, and adding it.
use std::collections::HashSet;

use super::choose::Refused;
use super::{Core, Runner, requirements};
use crate::state::Feature;

/// An item of the list, as [`requirements`] gives it: id, title, tier and line.
type Item = [String; 4];

impl Runner {
    /// The requirements list, the first line for each number. Empty if there is none or it cannot be read.
    ///
    /// It reads a file, so call it before taking the lock.
    pub(super) fn listed(&self) -> Vec<Item> {
        // an empty name would mean the project's folder
        if self.ctx.project.requirements.is_empty() {
            return vec![];
        }
        // not logged: the page asks every two seconds
        let Ok(text) = std::fs::read_to_string(self.ctx.requirements()) else {
            return vec![];
        };
        let tiers = self.ctx.cfg().tiers.clone();
        let mut seen = HashSet::new();
        let mut items = requirements(&text, &tiers);
        items.retain(|i| seen.insert(i[0].clone()));
        items
    }

    /// Add those of the numbers the page showed that are still in the list and not tasks.
    pub(super) fn include(&self, ids: &[String]) -> Refused {
        let items = self.listed();
        let mut c = self.lock();
        let new: Vec<&Item> = c
            .unlisted(&items)
            .into_iter()
            .filter(|i| ids.contains(&i[0]))
            .collect();
        if new.is_empty() {
            return Some("There is nothing left to add. The list has changed.".into());
        }
        let stops = self.ctx.cfg().stops.clone();
        // straight to the end: the board's moves can put a task at the top
        for [id, title, tier, line] in new.iter().copied() {
            let task = Feature::new(id, title, tier, line, &stops);
            c.s.features.insert(id.clone(), task);
            c.s.order.push(id.clone());
        }
        let added: Vec<&str> = new.iter().map(|i| i[0].as_str()).collect();
        c.event(&format!(
            "Added by you from the requirements list: {}",
            added.join(", ")
        ));
        c.report();
        None
    }
}

impl Core {
    /// The items that are not tasks. None until the first run has put the list in order.
    pub(super) fn unlisted<'a>(&self, items: &'a [Item]) -> Vec<&'a Item> {
        if self.ordering || self.s.triage.as_ref().is_none_or(|t| t.steps.is_empty()) {
            return vec![];
        }
        // a deleted task is still known, so it is not offered again
        items
            .iter()
            .filter(|i| !self.s.features.contains_key(&i[0]))
            .collect()
    }
}
