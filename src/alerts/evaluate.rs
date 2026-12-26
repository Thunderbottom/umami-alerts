//! Decides, from a rule's previous state and a fresh count, whether to email
//! and what the rule's next state is. No I/O, so every transition is tested.

use chrono::{DateTime, Duration, Utc};

use super::state::RuleState;
use crate::config::models::{AlertCheck, Comparison};

/// Why a rule wants an email this run.
#[derive(Debug, Clone, PartialEq)]
pub enum Transition {
    /// A threshold rule crossed its threshold.
    Firing { value: u64 },
    /// Still past its threshold, and `repeat_minutes` has passed since the
    /// last email.
    StillFiring { value: u64, since: DateTime<Utc> },
    /// Back on the right side of its threshold.
    Resolved { value: u64, since: DateTime<Utc> },
    /// A `new` rule saw `count` events after `since`.
    NewEvents { count: u64, since: DateTime<Utc> },
}

/// The time range to count, both ends inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Window {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// What to count for a rule this run, given that data is complete up to
/// `window_end`. `None`: nothing to count; call [`first_check`] instead.
pub fn window_for(
    check: &AlertCheck,
    previous: &RuleState,
    window_end: DateTime<Utc>,
) -> Option<Window> {
    match check {
        AlertCheck::Threshold { window, .. } => Some(Window {
            start: window_end - *window,
            end: window_end,
        }),
        AlertCheck::New => {
            // Continue straight after the last counted millisecond: Umami's
            // range is inclusive at both ends, so this neither skips nor
            // double-counts an event. A gap between runs (cron stopped, the
            // server was down) is covered by the next run.
            let start = previous.last_checked_at? + Duration::milliseconds(1);
            (start <= window_end).then_some(Window {
                start,
                end: window_end,
            })
        }
    }
}

/// The state of a `new` rule that has never run, or whose window has not
/// moved: start counting from `window_end`. Events from before the rule
/// existed are not emailed.
pub fn first_check(previous: &RuleState, window_end: DateTime<Utc>) -> RuleState {
    RuleState {
        last_checked_at: Some(
            previous
                .last_checked_at
                .map_or(window_end, |t| t.max(window_end)),
        ),
        ..previous.clone()
    }
}

/// The outcome of one rule for one run.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluation {
    pub transition: Option<Transition>,
    pub state: RuleState,
}

/// Applies a fresh `value`, counted over `window`, to the rule.
/// `now` is when this run happened; it is stored as when emails were sent.
pub fn evaluate(
    check: &AlertCheck,
    previous: &RuleState,
    value: u64,
    window: Window,
    now: DateTime<Utc>,
) -> Evaluation {
    match check {
        AlertCheck::New => Evaluation {
            transition: (value > 0).then_some(Transition::NewEvents {
                count: value,
                since: window.start,
            }),
            state: RuleState {
                last_checked_at: Some(window.end),
                ..previous.clone()
            },
        },
        AlertCheck::Threshold {
            comparison,
            threshold,
            repeat,
            notify_resolved,
            ..
        } => evaluate_threshold(
            *comparison,
            *threshold,
            *repeat,
            *notify_resolved,
            previous,
            value,
            now,
        ),
    }
}

/// Whether `repeat` has passed between the clock minute of `last` and that of
/// `now`. Seconds are ignored because cron works in whole minutes and runs
/// start a little early or late within theirs: comparing exact times would
/// skip a run that is a few hundred milliseconds short, and email one cron
/// interval late.
fn repeat_is_due(last: DateTime<Utc>, now: DateTime<Utc>, repeat: Duration) -> bool {
    let minute = |time: DateTime<Utc>| time.timestamp().div_euclid(60);
    minute(now) - minute(last) >= repeat.num_minutes()
}

fn evaluate_threshold(
    comparison: Comparison,
    threshold: u64,
    repeat: Option<Duration>,
    notify_resolved: bool,
    previous: &RuleState,
    value: u64,
    now: DateTime<Utc>,
) -> Evaluation {
    let breached = comparison.is_breached(value, threshold);

    match (breached, previous.firing_since) {
        (true, None) => Evaluation {
            transition: Some(Transition::Firing { value }),
            state: RuleState {
                firing_since: Some(now),
                last_notified_at: Some(now),
                ..previous.clone()
            },
        },
        (true, Some(since)) => {
            let repeat_due = match (repeat, previous.last_notified_at) {
                (Some(repeat), Some(last)) => repeat_is_due(last, now, repeat),
                // Firing but never emailed should not happen; email rather
                // than stay silent.
                (Some(_), None) => true,
                (None, _) => false,
            };
            if repeat_due {
                Evaluation {
                    transition: Some(Transition::StillFiring { value, since }),
                    state: RuleState {
                        last_notified_at: Some(now),
                        ..previous.clone()
                    },
                }
            } else {
                Evaluation {
                    transition: None,
                    state: previous.clone(),
                }
            }
        }
        (false, Some(since)) => Evaluation {
            transition: notify_resolved.then_some(Transition::Resolved { value, since }),
            state: RuleState {
                firing_since: None,
                last_notified_at: if notify_resolved {
                    Some(now)
                } else {
                    previous.last_notified_at
                },
                ..previous.clone()
            },
        },
        (false, None) => Evaluation {
            transition: None,
            state: previous.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 25, 12, minute, 0).unwrap()
    }

    fn above(threshold: u64, repeat_minutes: Option<i64>, notify_resolved: bool) -> AlertCheck {
        AlertCheck::Threshold {
            comparison: Comparison::Above,
            threshold,
            window: Duration::minutes(15),
            repeat: repeat_minutes.map(Duration::minutes),
            notify_resolved,
        }
    }

    fn window_ending(minute: u32) -> Window {
        Window {
            start: at(minute) - Duration::minutes(15),
            end: at(minute),
        }
    }

    #[test]
    fn threshold_window_is_the_last_window_minutes() {
        let window = window_for(&above(10, None, true), &RuleState::default(), at(30)).unwrap();
        assert_eq!(window, window_ending(30));
    }

    #[test]
    fn crossing_the_threshold_fires_once() {
        let check = above(10, None, true);
        let first = evaluate(&check, &RuleState::default(), 11, window_ending(0), at(0));
        assert_eq!(first.transition, Some(Transition::Firing { value: 11 }));
        assert_eq!(first.state.firing_since, Some(at(0)));

        let second = evaluate(&check, &first.state, 30, window_ending(5), at(5));
        assert_eq!(second.transition, None);
        assert_eq!(second.state, first.state);
    }

    #[test]
    fn equal_to_the_threshold_is_not_above() {
        let result = evaluate(
            &above(10, None, true),
            &RuleState::default(),
            10,
            window_ending(0),
            at(0),
        );
        assert_eq!(result.transition, None);
        assert_eq!(result.state.firing_since, None);
    }

    #[test]
    fn below_fires_under_the_threshold() {
        let check = AlertCheck::Threshold {
            comparison: Comparison::Below,
            threshold: 1,
            window: Duration::hours(6),
            repeat: None,
            notify_resolved: true,
        };
        let result = evaluate(&check, &RuleState::default(), 0, window_ending(0), at(0));
        assert_eq!(result.transition, Some(Transition::Firing { value: 0 }));
    }

    #[test]
    fn repeat_emails_again_only_after_repeat_minutes() {
        let check = above(10, Some(30), true);
        let fired = evaluate(&check, &RuleState::default(), 11, window_ending(0), at(0));

        let early = evaluate(&check, &fired.state, 12, window_ending(29), at(29));
        assert_eq!(early.transition, None);

        let due = evaluate(&check, &early.state, 13, window_ending(30), at(30));
        assert_eq!(
            due.transition,
            Some(Transition::StillFiring {
                value: 13,
                since: at(0)
            })
        );
        assert_eq!(due.state.firing_since, Some(at(0)));
        assert_eq!(due.state.last_notified_at, Some(at(30)));
    }

    #[test]
    fn recovering_resolves_and_clears_the_firing_state() {
        let check = above(10, None, true);
        let fired = evaluate(&check, &RuleState::default(), 11, window_ending(0), at(0));
        let resolved = evaluate(&check, &fired.state, 3, window_ending(20), at(20));

        assert_eq!(
            resolved.transition,
            Some(Transition::Resolved {
                value: 3,
                since: at(0)
            })
        );
        assert_eq!(resolved.state.firing_since, None);

        let again = evaluate(&check, &resolved.state, 11, window_ending(25), at(25));
        assert_eq!(again.transition, Some(Transition::Firing { value: 11 }));
    }

    #[test]
    fn notify_resolved_false_resolves_silently() {
        let check = above(10, None, false);
        let fired = evaluate(&check, &RuleState::default(), 11, window_ending(0), at(0));
        let resolved = evaluate(&check, &fired.state, 3, window_ending(20), at(20));

        assert_eq!(resolved.transition, None);
        assert_eq!(resolved.state.firing_since, None);
        assert_eq!(resolved.state.last_notified_at, Some(at(0)));
    }

    #[test]
    fn new_rule_starts_counting_from_its_first_run() {
        let fresh = RuleState::default();
        assert_eq!(window_for(&AlertCheck::New, &fresh, at(0)), None);
        assert_eq!(first_check(&fresh, at(0)).last_checked_at, Some(at(0)));
    }

    #[test]
    fn new_rule_counts_from_just_after_the_last_check() {
        let state = first_check(&RuleState::default(), at(0));
        let window = window_for(&AlertCheck::New, &state, at(5)).unwrap();
        assert_eq!(window.start, at(0) + Duration::milliseconds(1));
        assert_eq!(window.end, at(5));

        let result = evaluate(&AlertCheck::New, &state, 2, window, at(5));
        assert_eq!(
            result.transition,
            Some(Transition::NewEvents {
                count: 2,
                since: window.start
            })
        );
        assert_eq!(result.state.last_checked_at, Some(at(5)));
    }

    #[test]
    fn new_rule_with_no_events_moves_on_silently() {
        let state = first_check(&RuleState::default(), at(0));
        let window = window_for(&AlertCheck::New, &state, at(5)).unwrap();
        let result = evaluate(&AlertCheck::New, &state, 0, window, at(5));
        assert_eq!(result.transition, None);
        assert_eq!(result.state.last_checked_at, Some(at(5)));
    }

    #[test]
    fn new_rule_never_moves_its_checkpoint_backwards() {
        // If the clock or ingest_delay_seconds moves the window end back,
        // nothing is counted twice.
        let state = first_check(&RuleState::default(), at(10));
        assert_eq!(window_for(&AlertCheck::New, &state, at(5)), None);
        assert_eq!(first_check(&state, at(5)).last_checked_at, Some(at(10)));
    }
}
