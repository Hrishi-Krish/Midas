//! The user's daily spending limit: building pauses once when today has cost that much.
use serde_json::Value;

use super::choose::Refused;
use super::{Core, Runner};
use crate::util::round;

/// Every reason to pause that comes from the limit begins like this. The page looks for it too.
const OVER: &str = "Today's spending limit";
/// An amount has to be below this.
const TOO_MUCH: f64 = 100_000.0;

fn reached(limit: f64, cost: f64) -> String {
    format!(
        "{OVER} of ${limit:.2} is reached (${cost:.2} so far). Running agents finish their turn first. Go on to continue without a limit until midnight."
    )
}

/// What the user typed, in dollars and cents. 0: no limit. `None`: it is no amount.
fn amount(x: Option<&Value>) -> Option<f64> {
    let dollars = match x? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) if s.trim().is_empty() => 0.0,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    // the range also leaves out "nan" and "inf"
    (0.0..TOO_MUCH)
        .contains(&dollars)
        .then(|| round(dollars, 2))
}

impl Runner {
    /// Count what the agents have used, and pause building if today has reached the user's limit.
    pub fn watch_day(&self) {
        self.count();
        let (day, cost) = self.found().today();
        self.lock().check_day(&day, cost);
    }
}

impl Core {
    /// The only place where the limit pauses building, at most once a day.
    fn check_day(&mut self, day: &str, cost: f64) {
        let Some(limit) = self.s.limit.daily else {
            return;
        };
        if cost < limit
            || self.stopping
            || self.s.paused.is_some()
            || self.s.limit.daily_hit.as_deref() == Some(day)
        {
            return;
        }
        self.s.limit.daily_hit = Some(day.into()); // before the pause, which saves both
        self.pause(&reached(limit, cost), false);
    }

    /// Set or remove the limit. `day` and `cost` are today's.
    pub(super) fn set_daily(&mut self, d: &Value, day: &str, cost: f64) -> Refused {
        let Some(dollars) = amount(d.get("limit")) else {
            return Some("Give an amount in dollars, or leave it empty for no limit.".into());
        };
        let new = Some(dollars).filter(|x| *x > 0.0);
        if new.is_none() && self.s.limit.daily.is_none() {
            return None;
        }
        self.s.limit.daily = new;
        if new.is_some_and(|x| x > cost) {
            self.s.limit.daily_hit = None; // the new amount holds today
        }
        if self
            .s
            .paused
            .as_deref()
            .is_some_and(|x| x.starts_with(OVER))
        {
            // the user knows about this pause, so only its reason changes
            self.s.paused = Some(match new {
                None => {
                    format!("{OVER} was reached, and you have removed it since. Go on to continue.")
                }
                Some(x) if cost < x => format!(
                    "{OVER} was reached. It is now ${x:.2}, and ${cost:.2} is spent so far. Go on to continue up to that amount."
                ),
                Some(x) => {
                    self.s.limit.daily_hit = Some(day.into());
                    reached(x, cost)
                }
            });
        }
        self.event(&match new {
            Some(x) => format!("Daily spending limit set to ${x:.2} by you"),
            None => "Daily spending limit removed by you".into(),
        });
        self.check_day(day, cost);
        None
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn amounts_in_dollars_are_read_and_nothing_else() {
        let read = |x: Value| amount(Some(&x));
        for (typed, dollars) in [
            (json!("12.25"), 12.25),
            (json!(12.25), 12.25),
            (json!(" 10 "), 10.0),
            (json!(""), 0.0),
            (json!(0), 0.0),
            (json!("0"), 0.0),
        ] {
            assert_eq!(read(typed.clone()), Some(dollars), "{typed}");
        }
        for typed in [
            json!("x"),
            json!(-1),
            json!("-1"),
            json!("nan"),
            json!("inf"),
            json!(100_000),
            json!("1e9"),
            json!(null),
            json!(true),
        ] {
            assert_eq!(read(typed.clone()), None, "{typed}");
        }
        assert_eq!(amount(None), None, "a missing amount");
    }
}
