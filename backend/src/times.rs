//! Where the time went: what each step of a task took, what it usually takes, and about how much work is left.
use indexmap::IndexMap;

use crate::panel::{ORDER, place};
use crate::state::{Feature, State};
use crate::util::now;

/// How many finished tasks, latest first, say what is usual.
const RECENT: usize = 10;

/// The steps that are work. The last one in ORDER, the review, is up to the user.
fn work() -> &'static [&'static str] {
    const ALL: &[&str] = &ORDER;
    ALL.split_last().map_or(ALL, |(_, rest)| rest)
}

/// Seconds a task spent on a step in stages that began after `since` (0.0: all of them).
pub fn spent(f: &Feature, step: &str, since: f64) -> f64 {
    // building includes a look at the untouched code, the checks include their fixes, and the review the merge
    let also = match step {
        "build" => "baseline",
        "checks" => "fix",
        "review" => "land",
        _ => step,
    };
    f.trail
        .iter()
        .filter(|t| t.at > since && (t.step == step || t.step == also))
        .fold(0.0, |sum, t| sum + t.spent())
}

/// What each step usually takes, in seconds. None until two other tasks are finished.
pub fn usual(f: &Feature, s: &State) -> Option<IndexMap<&'static str, f64>> {
    let mut done: Vec<(f64, &Feature)> = s
        .features
        .values()
        .filter(|x| x.id != f.id && x.is(&["built", "approved", "merged"]))
        .filter_map(|x| Some((x.trail.last()?.at, x)))
        .collect();
    if done.len() < 2 {
        return None;
    }
    done.sort_by(|a, b| b.0.total_cmp(&a.0));
    done.truncate(RECENT);
    let middle = |step: &&'static str| {
        let mut all: Vec<f64> = done
            .iter()
            .map(|(_, x)| spent(x, step, 0.0))
            .filter(|secs| *secs >= 1.0) // less than that: the step did not run there
            .collect();
        all.sort_by(f64::total_cmp);
        let n = all.len();
        (n >= 2).then(|| (*step, f64::midpoint(all[(n - 1) / 2], all[n / 2])))
    };
    Some(work().iter().filter_map(middle).collect())
}

/// Seconds of work left on the task being built.
pub fn eta(f: &Feature, s: &State) -> Option<f64> {
    let held =
        s.paused.is_some() || s.unsaved.is_some() || s.away.is_some() || s.limit.until() > now();
    if f.status != "building" || held {
        return None;
    }
    let usual = usual(f, s)?;
    let current = place(f);
    let at = work().iter().position(|x| *x == current)?;
    let tested = format!("test-{}-", f.round);
    let tested = f.steps.keys().any(|k| k.starts_with(&tested));
    let since = f.from.as_ref().map_or(0.0, |x| x.at);
    let left = work()[at..].iter().filter(|step| {
        !(f.skips.iter().any(|x| x == *step)
            || f.mark(step).is_some()
            // while it waits for the OK, the current step is finished
            || **step == current && f.waiting().is_some()
            // after test fixes the checks run once more, and the test does not follow again
            || **step == "test" && current != "test" && tested)
    });
    left.filter_map(|step| {
        let usual = *usual.get(*step)?;
        Some(if *step == current {
            (usual - spent(f, step, since)).max(0.0)
        } else {
            usual
        })
    })
    .reduce(|a, b| a + b)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::state::{From, Gate, Mark, Trail, Unsaved};

    fn stage(step: &str, at: f64, end: Option<f64>) -> Trail {
        Trail {
            step: step.into(),
            text: step.into(),
            at,
            end,
            held: None,
            held_to: None,
            bad: None,
        }
    }

    /// A task whose stages took this many seconds each, one after the other.
    fn task(id: &str, status: &str, stages: &[(&str, f64)]) -> Feature {
        let mut f = Feature::new(id, "t", "", "", &[]);
        f.status = status.into();
        let mut at = 1000.0;
        for (step, secs) in stages {
            f.trail.push(stage(step, at, Some(at + secs)));
            at += secs;
        }
        f
    }

    fn state(tasks: impl IntoIterator<Item = Feature>) -> State {
        let mut s = State::empty();
        s.features = tasks.into_iter().map(|f| (f.id.clone(), f)).collect();
        s
    }

    /// Two finished tasks that took these times.
    fn history(stages: &[(&str, f64)]) -> State {
        state([task("A", "built", stages), task("B", "merged", stages)])
    }

    const ALL: [(&str, f64); 6] = [
        ("setup", 10.0),
        ("brainstorm", 20.0),
        ("plan", 30.0),
        ("build", 400.0),
        ("checks", 50.0),
        ("test", 600.0),
    ];

    /// The task being built, `secs` into the last of these stages.
    fn building(done: &[(&str, f64)], step: &str, secs: f64) -> Feature {
        let mut f = task("N", "building", done);
        f.env = serde_json::from_value(json!({"ws": "w", "branch": "b"})).unwrap();
        f.trail.push(stage(step, now() - secs, None));
        f
    }

    #[track_caller]
    fn about(f: &Feature, s: &State, secs: f64) {
        let got = eta(f, s).unwrap();
        assert!((got - secs).abs() < 5.0, "expected about {secs}, got {got}");
    }

    #[test]
    fn nothing_is_usual_before_two_other_tasks_are_finished() {
        let f = building(&[], "plan", 0.0);
        for n in 0..2 {
            let s = state((0..n).map(|i| task(&format!("A{i}"), "built", &ALL)));
            assert_eq!((usual(&f, &s), eta(&f, &s)), (None, None), "{n} finished");
        }
    }

    #[test]
    fn usual_is_the_middle_value() {
        let plans = |secs: &[f64]| {
            let s = state(
                secs.iter()
                    .enumerate()
                    .map(|(i, x)| task(&format!("A{i}"), "built", &[("plan", *x)])),
            );
            usual(&task("N", "ready", &[]), &s).unwrap()["plan"]
        };
        assert!((plans(&[90.0, 10.0, 20.0]) - 20.0).abs() < 1e-6);
        assert!((plans(&[90.0, 10.0, 40.0, 20.0]) - 30.0).abs() < 1e-6);
    }

    #[test]
    fn only_the_last_ten_finished_tasks_count() {
        let ten = (0..10).map(|i| {
            let secs = if i < 5 { 100.0 } else { 200.0 };
            task(&format!("A{i}"), "built", &[("plan", secs)])
        });
        let mut old = task("OLD", "built", &[("plan", 9000.0)]);
        old.trail[0].at = 1.0;
        old.trail[0].end = Some(9001.0);
        let mut all: Vec<Feature> = ten.collect();
        all.insert(3, old);
        let got = usual(&task("N", "ready", &[]), &state(all)).unwrap();
        assert!((got["plan"] - 150.0).abs() < 1e-6, "{got:?}");
    }

    #[test]
    fn short_and_single_steps_have_no_usual_time() {
        let s = state([
            task(
                "A",
                "built",
                &[("setup", 0.5), ("plan", 10.0), ("test", 7.0)],
            ),
            task("B", "built", &[("setup", 9.0), ("plan", 10.0)]),
        ]);
        let got = usual(&task("N", "ready", &[]), &s).unwrap();
        assert_eq!(got.keys().copied().collect::<Vec<_>>(), ["plan"]);
    }

    #[test]
    fn unfinished_tasks_and_the_task_itself_are_not_used() {
        let mut all: Vec<Feature> = ["failed", "paused", "deleted", "already_done", "building"]
            .iter()
            .map(|x| task(x, x, &ALL))
            .collect();
        let me = task("N", "built", &ALL);
        all.extend([me.clone(), task("A", "approved", &ALL)]);
        assert_eq!(usual(&me, &state(all)), None);
    }

    #[test]
    fn a_step_has_its_side_work_and_not_the_time_held_up() {
        let mut f = task(
            "A",
            "built",
            &[
                ("baseline", 5.0),
                ("build", 20.0),
                ("checks", 30.0),
                ("fix", 40.0),
                ("review", 50.0),
                ("land", 60.0),
            ],
        );
        f.trail[1].held = Some(12.0);
        for (step, secs) in [
            ("build", 13.0),
            ("checks", 70.0),
            ("review", 110.0),
            ("plan", 0.0),
        ] {
            let got = spent(&f, step, 0.0);
            assert!((got - secs).abs() < 1e-6, "{step}: {got}");
        }
    }

    #[test]
    fn what_is_left_is_the_rest_of_this_step_and_the_later_ones() {
        let s = history(&ALL);
        about(&building(&[], "build", 100.0), &s, 300.0 + 50.0 + 600.0);
        about(&building(&[], "build", 900.0), &s, 50.0 + 600.0);
    }

    #[test]
    fn skipped_and_marked_steps_are_left_out() {
        let s = history(&ALL);
        let mut f = building(&[], "build", 100.0);
        f.skips = vec!["test".into()];
        about(&f, &s, 350.0);
        f.marked.insert(
            "0-checks".into(),
            Mark {
                at: 1.0,
                text: String::new(),
                passed: true,
                old: None,
                result: None,
            },
        );
        about(&f, &s, 300.0);
    }

    #[test]
    fn while_waiting_for_the_ok_only_later_steps_count() {
        let mut f = building(&[], "plan", 0.0);
        f.gate = Some(Gate {
            key: "0-plan".into(),
            step: "plan".into(),
            since: 1.0,
            answer: None,
            text: String::new(),
            n: 0,
        });
        about(&f, &history(&ALL), 1050.0);
    }

    #[test]
    fn after_a_task_is_sent_back_only_later_work_counts() {
        let mut f = building(&[("build", 390.0)], "build", 100.0);
        f.from = Some(From {
            step: "build".into(),
            at: now() - 200.0,
        });
        about(&f, &history(&ALL), 950.0);
    }

    #[test]
    fn checks_after_a_test_do_not_add_the_test_again() {
        let mut f = building(&[], "checks", 0.0);
        f.steps.insert("test-0-1".into(), json!({}));
        about(&f, &history(&ALL), 50.0);
    }

    #[test]
    fn there_is_no_estimate_while_nobody_works_or_nothing_is_known() {
        let f = building(&[], "build", 0.0);
        let mut s = history(&ALL);
        s.paused = Some("you pressed Pause".into());
        assert_eq!(eta(&f, &s), None, "paused");
        s.paused = None;
        s.limit.until = Some(now() + 60.0);
        assert_eq!(eta(&f, &s), None, "at the usage limit");
        s.limit.until = None;
        s.away = Some(crate::away::Away::default());
        assert_eq!(eta(&f, &s), None, "Claude cannot be reached");
        s.away = None;
        let e = std::io::Error::other("odd");
        s.unsaved = Some(Unsaved::new("state.json".into(), &e));
        assert_eq!(eta(&f, &s), None, "the task list cannot be saved");
        let mut off = f.clone();
        off.status = "paused".into();
        assert_eq!(eta(&off, &history(&ALL)), None, "not building");
        assert_eq!(eta(&f, &history(&[("plan", 30.0)])), None, "no usual time");
    }
}
