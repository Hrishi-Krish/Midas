//! Why a run of an agent ended without a good result. It is written to the agent's log and read by the counters.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::re;
use crate::util::{field, first, truthy};

/// Given for every way the user ends an agent.
const ENDED_BY_YOU: &str = "Stop building and pausing a task end agents mid-sentence. Pause building lets them finish their turn first, so nothing is done twice.";

/// Why a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    Stopped,
    Paused,
    Dropped,
    Limit,
    Budget,
    Auth,
    Silent,
    Error,
    PushStopped,
    Late,
}

/// Whether Claude ended because the usage is used up.
pub fn limit_said(text: &str) -> bool {
    re!(r"(?i)usage limit|rate limit|hit your .*limit|limit reached").is_match(text)
}

impl Ended {
    /// What Claude's `result` line says: only `Budget`, `Limit`, `Auth` or `Error`. None: it went well.
    pub fn of(result: &Value) -> Option<Ended> {
        if field(result, "subtype").contains("budget") {
            return Some(Ended::Budget);
        }
        if !truthy(result.get("is_error")) {
            return None;
        }
        let said = first(result, &["result", "errors"]);
        Some(if limit_said(&said) {
            Ended::Limit
        } else if re!(r"(?i)log ?in|authenticat|oauth").is_match(&said) {
            Ended::Auth
        } else {
            Ended::Error
        })
    }

    /// The reason in words.
    pub fn label(self) -> &'static str {
        match self {
            Ended::Stopped => "ended by Stop building or by closing Midas",
            Ended::Paused => "ended by pausing the task",
            Ended::Dropped => "ended by skipping or deleting the task",
            Ended::Limit => "ended by Claude's usage limit",
            Ended::Budget => "reached the budget",
            Ended::Auth => "ended because Claude was signed out",
            Ended::Silent => "silent for 45 minutes",
            Ended::Error => "ended with an error",
            Ended::PushStopped => "ended by Stop the push",
            Ended::Late => "reached its time limit",
        }
    }

    /// What the user can do about it.
    pub fn advice(self) -> &'static str {
        match self {
            Ended::Stopped | Ended::Paused | Ended::Dropped => ENDED_BY_YOU,
            Ended::Limit => {
                "Nothing is lost at a usage limit: the agent carries on after the reset. A lower pause_at_usage in config.json makes Midas wait earlier."
            }
            Ended::Budget => {
                "A task that reaches its budget is usually too big for one go. Ask for a smaller version or split it."
            }
            Ended::Auth => "Run claude auth login before you start building.",
            Ended::Silent => {
                "Open the silent agent's activity to see which command it was waiting for."
            }
            Ended::Error => {
                "Open the activity of the agent that had an error to see what went wrong."
            }
            Ended::PushStopped => {
                "Stopping a push ends the agent that settles its conflict, and the next push starts that over. If you can wait, let it finish."
            }
            Ended::Late => {
                "Settling a conflict ends after an hour. Settle that one yourself, or tell the agent how when you try again."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_result_line_says_how_it_went() {
        let bad = |said: &str| json!({"subtype": "success", "is_error": true, "result": said});
        for (line, want) in [
            (json!({"subtype": "success", "is_error": false}), None),
            (
                json!({"subtype": "error_max_budget_usd", "is_error": true}),
                Some(Ended::Budget),
            ),
            (bad("You've hit your session limit"), Some(Ended::Limit)),
            (bad("Please log in again"), Some(Ended::Auth)),
            (bad("overloaded"), Some(Ended::Error)),
            (
                json!({"is_error": true, "errors": ["OAuth token expired"]}),
                Some(Ended::Auth),
            ),
        ] {
            assert_eq!(Ended::of(&line), want, "{line}");
        }
    }

    #[test]
    fn every_reason_survives_the_log() {
        for x in [
            Ended::Stopped,
            Ended::Paused,
            Ended::Dropped,
            Ended::Limit,
            Ended::Budget,
            Ended::Auth,
            Ended::Silent,
            Ended::Error,
            Ended::PushStopped,
            Ended::Late,
        ] {
            let written = serde_json::to_string(&x).unwrap();
            assert_eq!(serde_json::from_str::<Ended>(&written).unwrap(), x);
        }
    }
}
