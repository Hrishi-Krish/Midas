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
    Unreachable,
}

/// Whether Claude ended because the usage is used up.
pub fn limit_said(text: &str) -> bool {
    re!(r"(?i)usage limit|rate limit|hit your .*limit|limit reached").is_match(text)
}

/// Whether an older Claude Code, which has no field for it, says that it could not reach Claude.
fn unreachable_said(text: &str) -> bool {
    re!(r"(?i)^\s*(API Error|Unable to connect|Request timed out)").is_match(text)
        && re!(r"(?i)unable to connect|request timed out|connection (error|refused|reset|closed|timed out)|\bE(CONN\w+|NOTFOUND|TIMEDOUT|AI_AGAIN)\b|fetch failed|overloaded|^\s*API Error:?\s*\(?5\d\d\b").is_match(text)
}

/// Whether this is an `assistant` line that Claude Code wrote itself to report an error.
pub fn from_claude_code(line: &Value) -> bool {
    truthy(line.get("is_api_error_message")) || line["message"]["model"] == "<synthetic>"
}

impl Ended {
    /// What Claude's `result` line says: only `Budget`, `Unreachable`, `Limit`, `Auth` or `Error`. None: it went well.
    pub fn of(result: &Value) -> Option<Ended> {
        if field(result, "subtype").contains("budget") {
            return Some(Ended::Budget);
        }
        if !truthy(result.get("is_error")) {
            return None;
        }
        let said = first(result, &["result", "errors"]);
        let status = &result["api_error_status"];
        let down = matches!(
            result["api_error"].as_str(),
            Some("connection_failed" | "request_timeout")
        ) || status.as_u64().is_some_and(|x| x >= 500);
        Some(if down {
            Ended::Unreachable
        } else if limit_said(&said) {
            Ended::Limit
        } else if status.is_null() && unreachable_said(&said) {
            Ended::Unreachable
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
            Ended::Unreachable => "could not reach Claude",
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
            Ended::Unreachable => {
                "Nothing is lost when Claude cannot be reached: Midas waits and tries again by itself."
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
    fn an_outage_is_told_from_other_errors() {
        let status = |code: u16, said: &str| json!({"is_error": true, "result": said, "api_error": null, "api_error_status": code});
        let old = |said: &str| json!({"is_error": true, "result": said});
        for (line, want) in [
            (
                json!({"is_error": true, "result": "x", "api_error": "connection_failed", "api_error_status": null}),
                Ended::Unreachable,
            ),
            (
                json!({"is_error": true, "result": "x", "api_error": "request_timeout", "api_error_status": null}),
                Ended::Unreachable,
            ),
            (status(529, "API Error: 529"), Ended::Unreachable),
            (status(500, "API Error: 500"), Ended::Unreachable),
            (status(503, "API Error: 503"), Ended::Unreachable),
            (status(400, "API Error: 400 overloaded"), Ended::Error),
            (status(401, "Please log in again"), Ended::Auth),
            (status(429, "rate limit"), Ended::Limit),
            (
                old(
                    "API Error: Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)",
                ),
                Ended::Unreachable,
            ),
            (old("Unable to connect to API"), Ended::Unreachable),
            (old("API Error: 529 overloaded"), Ended::Unreachable),
            (
                old("Request timed out. If the API is slow to answer, try again"),
                Ended::Unreachable,
            ),
            (old("API Error: Request timed out."), Ended::Unreachable),
            (old("The command said: Request timed out"), Ended::Error),
            (old("API Error: 400 max 500 tokens"), Ended::Error),
            (old("The page says ECONNREFUSED"), Ended::Error),
        ] {
            assert_eq!(Ended::of(&line), Some(want), "{line}");
        }
    }

    #[test]
    fn claude_codes_own_lines_are_known() {
        for (line, want) in [
            (json!({"is_api_error_message": true}), true),
            (json!({"message": {"model": "<synthetic>"}}), true),
            (
                json!({"message": {"model": "claude-x", "content": []}}),
                false,
            ),
        ] {
            assert_eq!(from_claude_code(&line), want, "{line}");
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
            Ended::Unreachable,
        ] {
            let written = serde_json::to_string(&x).unwrap();
            assert_eq!(serde_json::from_str::<Ended>(&written).unwrap(), x);
        }
    }
}
