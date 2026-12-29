//! REPORT.md: what was built, what was decided without the user, what needs them.
use serde_json::Value;

use super::Core;
use crate::panel;
use crate::state::Feature;
use crate::util::{clock, field, number, truthy};

/// Where a task's work is, in two words.
fn stands(f: &Feature) -> &'static str {
    match &f.git.sum {
        Some(n) if n.left == 0 && n.local > 0 => "committed, not pushed",
        Some(n) if n.left == 0 && n.pushed > 0 => "pushed",
        Some(n) if n.left == 0 => "no changes",
        _ => "not committed",
    }
}

fn built(f: &Feature, result: &Value) -> Vec<String> {
    let (t, by) = (&result["test"], |s: &str| {
        result["by"]
            .as_array()
            .is_some_and(|x| x.iter().any(|y| y == s))
    });
    let bad: Vec<&String> = result["checks"]
        .as_object()
        .map(|x| x.keys().collect())
        .unwrap_or_default();
    let files: usize = result["files"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|x| x.1.as_array().map_or(0, Vec::len))
        .sum();
    let env = f.env.as_ref();
    let checks = if by("checks") {
        "done by you".into()
    } else if truthy(result.get("unchecked")) {
        "skipped".into()
    } else if bad.is_empty() {
        "no new failures".into()
    } else {
        format!(
            "NEW FAILURES in {}",
            bad.iter()
                .map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let test = if by("test") {
        "- Test: done by you".into()
    } else {
        let end = if truthy(t.get("incomplete")) {
            format!(". NOT FINISHED: {}", field(t, "incomplete"))
        } else {
            String::new()
        };
        format!(
            "- Test cases: {} passed, {} failed, {} for you to run{end}",
            number(t, "passed"),
            number(t, "failed"),
            number(t, "manual")
        )
    };
    let mut o = vec![
        format!(
            "### {} {}{}",
            f.id,
            f.title,
            if f.status == "built" {
                String::new()
            } else {
                format!(" ({})", f.status)
            }
        ),
        String::new(),
        format!(
            "- Branch `{}` in `{}`, {}, {files} files changed",
            env.map_or("", |e| &e.branch),
            env.map_or("", |e| &e.ws),
            stands(f)
        ),
        format!("- Checks: {checks}"),
        test,
        format!(
            "- Cost: ${:.2}, of which testing ${:.2}",
            f.cost(),
            f.tester_cost() + f.app_spend + f.test_spent
        ),
        format!(
            "- Documents: `{}` (start with test_cases.md)",
            f.work.as_deref().unwrap_or("")
        ),
    ];
    if let Some(review) = f.land.as_ref().and_then(|x| x.review.as_ref()) {
        let found = match review.must.len() {
            0 => "no problems found".into(),
            n => format!("{n} thing(s) must be fixed"),
        };
        o.push(format!(
            "- Review: {found}, {} remark(s)",
            review.remarks.len()
        ));
    }
    if !f.decisions.is_empty() {
        o.push("- Choices the agents made:".into());
        o.extend(f.decisions.iter().map(|d| format!("  - {d}")));
    }
    o.push(String::new());
    o
}

impl Core {
    pub fn report(&self) {
        let or_nothing = |x: Vec<String>| {
            if x.is_empty() {
                vec!["Nothing.".to_string()]
            } else {
                x
            }
        };
        let qs = &self.s.questions;
        let mut o: Vec<String> = [
            "# Midas report",
            "",
            &format!(
                "Updated {}. Costs are Claude's own estimates at API prices.",
                clock()
            ),
            "",
            "## Waiting for your answer",
            "",
        ]
        .map(String::from)
        .into();
        let open = qs.iter().filter(|q| {
            panel::open(&q.state)
                && self
                    .s
                    .features
                    .get(&q.feature)
                    .is_none_or(|f| f.status != "deleted")
        });
        o.extend(or_nothing(
            open.map(|q| {
                let (rec, aside) = (
                    if q.recommended.is_empty() {
                        "none"
                    } else {
                        &q.recommended
                    },
                    if q.state == "parked" {
                        "The feature is set aside until you answer."
                    } else {
                        ""
                    },
                );
                format!(
                    "- **{}**: {} Recommended: {rec}. {aside}",
                    q.feature, q.question
                )
            })
            .collect(),
        ));
        o.extend(
            self.ordered()
                .filter(|f| f.status != "deleted")
                .filter_map(|f| {
                    Some(format!(
                        "- **{} {}**: the {} waits for your OK.",
                        f.id,
                        f.title,
                        f.waiting()?.step
                    ))
                }),
        );
        o.extend(["", "## Decided without you (no reply in time)", ""].map(String::from));
        o.extend(or_nothing(
            qs.iter()
                .filter(|q| q.state == "auto")
                .map(|q| {
                    format!(
                        "- **{}**: {} Went with: {}",
                        q.feature,
                        q.question,
                        q.answer.as_deref().unwrap_or("")
                    )
                })
                .collect(),
        ));
        o.extend(["", "## Built, ready for review", ""].map(String::from));
        o.extend(
            self.ordered()
                .filter(|f| f.is(&["built", "merged", "approved"]))
                .filter_map(|f| Some(built(f, f.result.as_ref()?)))
                .flatten(),
        );
        o.extend(["## Not built", ""].map(String::from));
        let not = self.ordered().filter(|f| {
            f.is(&[
                "failed",
                "paused",
                "skipped",
                "waiting",
                "in_progress",
                "already_done",
            ])
        });
        o.extend(or_nothing(
            not.map(|f| {
                format!(
                    "- **{} {}**: {}. {}",
                    f.id,
                    f.title,
                    f.status.replace('_', " "),
                    f.note
                )
            })
            .collect(),
        ));
        o.extend(
            self.ordered()
                .filter(|f| f.status == "ready")
                .map(|f| (f, self.unmet(f)))
                .filter(|x| !x.1.is_empty())
                .map(|(f, w)| {
                    format!(
                        "- **{} {}**: waits for {} to be merged",
                        f.id,
                        f.title,
                        w.join(", ")
                    )
                }),
        );
        let file = self.ctx.report();
        if let Err(e) = std::fs::write(&file, o.join("\n") + "\n") {
            tracing::error!(file = %file.display(), error = %e, "the report was not written");
        }
    }
}
