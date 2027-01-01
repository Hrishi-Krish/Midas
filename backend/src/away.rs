//! The wait while Claude cannot be reached: one for all agents, with growing intervals and no end.
use crate::util::now;

/// Seconds until the next try after each failure in a row. The last one repeats without an end.
const WAITS: [f64; 5] = [30.0, 60.0, 120.0, 300.0, 600.0];

/// Claude cannot be reached. All agents wait for the same next try.
#[derive(Clone, Debug, Default)]
pub struct Away {
    /// What Claude Code said.
    pub why: String,
    /// When the next try may begin. In the past: it is under way.
    pub until: f64,
    /// When the wait was last set. What a run says that began before this is old news.
    set: f64,
    tries: usize,
}

impl Away {
    /// A run that began at `began` could not reach Claude: the next try is further off.
    /// `pace`: the part of its time that the wait takes, 1 except in tests.
    pub fn failed(&mut self, began: f64, now: f64, why: &str, pace: f64) {
        if began < self.set {
            return;
        }
        self.tries += 1;
        let wait = WAITS[self.tries.min(WAITS.len()) - 1];
        (self.set, self.until) = (now, now + wait * pace);
        self.why = why.into();
    }

    /// Whether the next try has yet to come.
    pub fn waits(&self) -> bool {
        now() < self.until
    }

    /// Whether an answer to a run that began at `began` ends the wait.
    pub fn ended_by(&self, began: f64) -> bool {
        began >= self.set
    }

    /// Try at once, and start the intervals over.
    pub fn try_now(&mut self) {
        (self.until, self.tries) = (now(), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long the next try is off after one more failure.
    fn fail(a: &mut Away, at: f64) -> f64 {
        a.failed(at, at, "why", 1.0);
        a.until - at
    }

    #[test]
    fn the_intervals_grow_up_to_ten_minutes() {
        let mut a = Away::default();
        let got: Vec<f64> = (0..6)
            .map(|n| fail(&mut a, f64::from(n) * 1000.0))
            .collect();
        for (got, want) in got.iter().zip([30.0, 60.0, 120.0, 300.0, 600.0, 600.0]) {
            assert!((got - want).abs() < 1e-6, "{got} is not {want}");
        }
    }

    #[test]
    fn a_run_that_began_before_the_wait_was_set_changes_nothing() {
        let mut a = Away::default();
        fail(&mut a, 100.0);
        let until = a.until;
        a.failed(99.0, 200.0, "later news", 1.0);
        assert!((a.until - until).abs() < 1e-6);
        assert_eq!(a.why, "why");
        assert!(!a.ended_by(99.0));
        assert!(a.ended_by(100.0));
    }

    #[test]
    fn trying_at_once_starts_the_intervals_over() {
        let mut a = Away::default();
        fail(&mut a, 100.0);
        fail(&mut a, 200.0);
        a.try_now();
        assert!(!a.waits());
        assert!(a.ended_by(200.0));
        assert!((fail(&mut a, 300.0) - 30.0).abs() < 1e-6);
    }
}
