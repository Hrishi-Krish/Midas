//! Time the computer spends asleep does not count against a reply or a silent agent.
use crate::os;
use crate::util::now;

use super::Core;

/// Clocks drift apart a little by themselves. Less than this waits until more has come together.
const SLACK: f64 = 5.0;

/// The wall clock, and one that stands still during sleep, as they were when they were last compared.
#[derive(Clone, Copy, Debug)]
pub struct Clocks {
    pub wall: f64,
    pub awake: f64,
}

impl Clocks {
    pub fn read() -> Clocks {
        Clocks {
            wall: now(),
            awake: os::awake(),
        }
    }

    /// How long the computer slept since these readings, if long enough to matter.
    fn slept(&mut self, new: Clocks) -> Option<f64> {
        let gap = (new.wall - self.wall) - (new.awake - self.awake);
        // Otherwise the old readings stay, so that short sleeps add up.
        if gap.abs() < SLACK {
            return None;
        }
        *self = new;
        (gap > 0.0).then_some(gap) // below zero: the clock was set back
    }
}

impl Core {
    /// Moves the times that limits are measured from by the time the computer slept.
    pub(super) fn slept(&mut self) {
        let new = Clocks::read();
        let Some(gap) = self.clocks.slept(new) else {
            return;
        };
        for q in self.s.questions.iter_mut().filter(|q| q.state == "open") {
            q.deadline += gap;
        }
        // A wait that began during the gap must not start in the future.
        let later = |at: f64| (at + gap).min(new.wall);
        let gates = self.s.features.values_mut().filter_map(|f| f.gate.as_mut());
        for g in gates.filter(|g| g.answer.is_none()) {
            g.since = later(g.since);
        }
        for at in self.heard.values_mut() {
            *at = later(*at);
        }
        tracing::info!(
            seconds = gap.round(),
            "the computer slept; reply times moved"
        );
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: Clocks = Clocks {
        wall: 1000.0,
        awake: 50.0,
    };

    /// What is noticed after each stretch of (time awake, time asleep).
    fn noticed(stretches: &[(f64, f64)]) -> Vec<Option<f64>> {
        let (mut last, mut new) = (START, START);
        stretches
            .iter()
            .map(|(awake, asleep)| {
                new.wall += awake + asleep;
                new.awake += awake;
                last.slept(new)
            })
            .collect()
    }

    #[track_caller]
    fn check(stretches: &[(f64, f64)], expected: &[Option<f64>]) {
        let got = noticed(stretches);
        let close = |(a, b): (&Option<f64>, &Option<f64>)| match (a, b) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-6,
            (None, None) => true,
            _ => false,
        };
        assert!(
            got.len() == expected.len() && got.iter().zip(expected).all(close),
            "noticed {got:?}, expected {expected:?}"
        );
    }

    #[test]
    fn a_sleep_is_counted_once() {
        check(&[(0.0, 3600.0), (0.0, 0.0)], &[Some(3600.0), None]);
    }

    #[test]
    fn time_awake_is_no_sleep() {
        check(&[(3600.0, 0.0)], &[None]);
    }

    #[test]
    fn time_awake_around_a_sleep_is_not_counted() {
        check(&[(600.0, 3600.0), (600.0, 0.0)], &[Some(3600.0), None]);
    }

    #[test]
    fn short_sleeps_add_up() {
        check(
            &[(10.0, 2.0), (10.0, 2.0), (10.0, 2.0)],
            &[None, None, Some(6.0)],
        );
    }

    #[test]
    fn each_long_sleep_is_counted() {
        check(&[(1.0, 100.0), (1.0, 200.0)], &[Some(100.0), Some(200.0)]);
    }

    #[test]
    fn a_clock_set_back_moves_nothing() {
        check(&[(0.0, -3600.0), (0.0, 600.0)], &[None, Some(600.0)]);
    }

    #[test]
    fn a_clock_set_forward_counts_as_sleep() {
        check(&[(1.0, 7200.0)], &[Some(7200.0)]);
    }
}
