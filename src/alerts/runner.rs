//! One alerts run for one website: count each rule, decide, email.

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use handlebars::Handlebars;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tracing::debug;

use super::{
    evaluate::{evaluate, first_check, window_for, Transition, Window},
    state::{RuleState, RuleStates, WebsiteState},
};
use crate::{
    api::{models::to_count, UmamiClient},
    config::models::{duration_phrase, AlertCheck, AlertRule, AlertTarget, WebsiteConfig},
    error::{AppError, Result},
    mailer::Mailer,
};

pub const ALERT_TEMPLATE: &str = "alert";

#[derive(Clone)]
pub struct AlertRunner {
    template: Arc<Handlebars<'static>>,
    mailer: Mailer,
    ingest_delay: Duration,
}

/// The colour of an item's status badge, ordered from least to most urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Tone {
    Resolved,
    New,
    Firing,
}

impl Tone {
    /// The subject line's tag when this is the most urgent item.
    fn tag(self) -> &'static str {
        match self {
            Tone::Resolved => "RESOLVED",
            Tone::New => "EVENT",
            Tone::Firing => "ALERT",
        }
    }
}

/// One rule's line in the email.
#[derive(Debug, Clone, Serialize)]
struct AlertItem {
    /// "Firing", "Still firing", "Resolved" or "New events".
    status: &'static str,
    /// Picks the CSS class of the status badge.
    tone: Tone,
    name: String,
    rule: String,
    detail: String,
}

/// The result of one website's run.
#[derive(Debug)]
pub struct WebsiteRun {
    /// The state to save.
    pub state: WebsiteState,
    /// What went wrong: rules that could not be counted and recipients who
    /// could not be emailed. Empty when everything succeeded.
    pub failures: Vec<String>,
}

/// What one recipient is to be told, and the rule states to save for them.
struct RecipientRun {
    items: Vec<AlertItem>,
    /// Once they have been told.
    next: RuleStates,
    /// If the email fails: what was saved before, so the next run tries again,
    /// plus this run's starting points for `new` rules. A starting point tells
    /// the recipient nothing, and dropping it would lose the events between
    /// this run and the next.
    if_unsent: RuleStates,
}

#[derive(Debug, Serialize)]
struct AlertEmail {
    website_name: String,
    dashboard_url: String,
    checked_at: String,
    items: Vec<AlertItem>,
}

impl AlertRunner {
    pub fn new(template: Arc<Handlebars<'static>>, mailer: Mailer, ingest_delay: Duration) -> Self {
        Self {
            template,
            mailer,
            ingest_delay,
        }
    }

    /// Checks every rule of `website` and emails each alert recipient what
    /// changed for them, in one message. State is kept per recipient and
    /// holds only configured recipients and rules.
    ///
    /// Failures do not stop the run. A rule that cannot be counted keeps its
    /// previous state, and a recipient who cannot be emailed keeps theirs
    /// (gaining only the starting points of `new` rules that had none), so the
    /// next run tries again: an alert is never marked as sent when it was not.
    pub async fn run(
        &self,
        client: &UmamiClient,
        token: &str,
        website: &WebsiteConfig,
        previous: &WebsiteState,
        now: DateTime<Utc>,
    ) -> WebsiteRun {
        let window_end = now - self.ingest_delay;
        let recipients = website.alert_recipients();
        let mut failures = Vec::new();

        let windows = windows_by_rule(&website.alerts, previous, recipients, window_end);
        let mut counts = HashMap::new();
        for rule in &website.alerts {
            // Merged only when every window succeeds: a rule with a missing
            // count has failed, and keeps its state for every recipient.
            let mut rule_counts = Vec::new();
            for &window in windows.get(rule.name.as_str()).into_iter().flatten() {
                match self
                    .count(client, token, &website.id, &rule.target, window)
                    .await
                {
                    Ok(value) => {
                        debug!(
                            "Alert {}: {} = {} from {} to {}",
                            rule.name,
                            rule.describe(),
                            value,
                            window.start,
                            window.end
                        );
                        rule_counts.push(((rule.name.as_str(), window), value));
                    }
                    Err(e) => {
                        failures.push(format!("Alert \"{}\": {e}", rule.name));
                        rule_counts.clear();
                        break;
                    }
                }
            }
            counts.extend(rule_counts);
        }

        let mut state = WebsiteState::new();
        let nothing_saved = RuleStates::new();
        for recipient in recipients {
            let RecipientRun {
                items,
                next,
                if_unsent,
            } = evaluate_recipient(
                &website.alerts,
                &counts,
                previous.get(recipient).unwrap_or(&nothing_saved),
                website,
                window_end,
                now,
            );

            if items.is_empty() {
                debug!("No alerts to send to {} for {}", recipient, website.name);
                state.insert(recipient.clone(), next);
                continue;
            }

            match self.deliver(client, website, recipient, now, items).await {
                Ok(()) => {
                    state.insert(recipient.clone(), next);
                }
                Err(e) => {
                    failures.push(format!("Recipient {recipient}: {e}"));
                    state.insert(recipient.clone(), if_unsent);
                }
            }
        }

        WebsiteRun { state, failures }
    }

    /// Emails `items` to one recipient.
    async fn deliver(
        &self,
        client: &UmamiClient,
        website: &WebsiteConfig,
        recipient: &str,
        now: DateTime<Utc>,
        items: Vec<AlertItem>,
    ) -> Result<()> {
        let subject = subject(&website.name, &items);
        let html = self.render(client, website, now, items)?;
        self.mailer.send_html_to(recipient, &subject, &html).await
    }

    /// What `target` counted on the website during `window`.
    async fn count(
        &self,
        client: &UmamiClient,
        token: &str,
        website_id: &str,
        target: &AlertTarget,
        window: Window,
    ) -> Result<u64> {
        let start = window.start.timestamp_millis();
        let end = window.end.timestamp_millis();

        let value = match target {
            AlertTarget::Event(event) => {
                return client
                    .get_event_count(token, website_id, event, start, end)
                    .await
            }
            AlertTarget::Pageviews => {
                client
                    .get_stats(token, website_id, start, end)
                    .await?
                    .pageviews
            }
            AlertTarget::Visitors => {
                client
                    .get_stats(token, website_id, start, end)
                    .await?
                    .visitors
            }
            AlertTarget::Visits => {
                client
                    .get_stats(token, website_id, start, end)
                    .await?
                    .visits
            }
        };
        Ok(to_count(value))
    }

    fn render(
        &self,
        client: &UmamiClient,
        website: &WebsiteConfig,
        now: DateTime<Utc>,
        items: Vec<AlertItem>,
    ) -> Result<String> {
        let email = AlertEmail {
            website_name: website.name.clone(),
            dashboard_url: client.website_url(&website.id),
            checked_at: local_time(now, website.timezone),
            items,
        };
        self.template
            .render(ALERT_TEMPLATE, &email)
            .map_err(|e| AppError::Template(format!("Failed to render alert: {e}")))
    }
}

/// The saved state of `rule`, or a fresh one when there is none or the rule
/// has since been edited to check something else.
fn current_state(rule: &AlertRule, saved: Option<&RuleState>) -> RuleState {
    let fingerprint = rule.fingerprint();
    saved
        .filter(|state| state.fingerprint == fingerprint)
        .cloned()
        .unwrap_or_else(|| RuleState {
            fingerprint,
            ..RuleState::default()
        })
}

/// The time ranges to count for each rule, by rule name. Recipients usually
/// share one range; a `new` rule has more when some are behind the others.
fn windows_by_rule<'a>(
    rules: &'a [AlertRule],
    previous: &WebsiteState,
    recipients: &[String],
    window_end: DateTime<Utc>,
) -> HashMap<&'a str, HashSet<Window>> {
    rules
        .iter()
        .map(|rule| {
            let windows = recipients
                .iter()
                .filter_map(|recipient| {
                    let saved = previous
                        .get(recipient)
                        .and_then(|states| states.get(&rule.name));
                    window_for(&rule.check, &current_state(rule, saved), window_end)
                })
                .collect();
            (rule.name.as_str(), windows)
        })
        .collect()
}

/// Applies this run's `counts` to one recipient's `prior` rule states. A rule
/// with no count for its window could not be counted, and keeps its prior
/// state.
fn evaluate_recipient(
    rules: &[AlertRule],
    counts: &HashMap<(&str, Window), u64>,
    prior: &RuleStates,
    website: &WebsiteConfig,
    window_end: DateTime<Utc>,
    now: DateTime<Utc>,
) -> RecipientRun {
    let mut items = Vec::new();
    let mut next = RuleStates::new();
    let mut if_unsent = RuleStates::new();

    for rule in rules {
        let saved = prior.get(&rule.name);
        let current = current_state(rule, saved);

        let Some(window) = window_for(&rule.check, &current, window_end) else {
            debug!("Alert {}: starting to count from {}", rule.name, window_end);
            let started = first_check(&current, window_end);
            if_unsent.insert(rule.name.clone(), started.clone());
            next.insert(rule.name.clone(), started);
            continue;
        };

        if let Some(saved) = saved {
            if_unsent.insert(rule.name.clone(), saved.clone());
        }

        let Some(&value) = counts.get(&(rule.name.as_str(), window)) else {
            if let Some(saved) = saved {
                next.insert(rule.name.clone(), saved.clone());
            }
            continue;
        };

        let evaluation = evaluate(&rule.check, &current, value, window, now);
        debug!("Alert {}: {:?}", rule.name, evaluation.transition);
        if let Some(transition) = &evaluation.transition {
            items.push(describe_transition(rule, transition, website.timezone));
        }
        next.insert(rule.name.clone(), evaluation.state);
    }

    RecipientRun {
        items,
        next,
        if_unsent,
    }
}

/// The email line for one rule's transition, with times in `tz`.
fn describe_transition(rule: &AlertRule, transition: &Transition, tz: Tz) -> AlertItem {
    let window = match rule.check {
        AlertCheck::Threshold { window, .. } => duration_phrase(window),
        AlertCheck::New => String::new(),
    };

    let (status, tone, detail) = match transition {
        Transition::Firing { value } => (
            "Firing",
            Tone::Firing,
            format!("{} in the last {window}.", rule.counted(*value)),
        ),
        Transition::StillFiring { value, since } => (
            "Still firing",
            Tone::Firing,
            format!(
                "{} in the last {window}. Firing since {}.",
                rule.counted(*value),
                local_time(*since, tz)
            ),
        ),
        Transition::Resolved { value, since } => (
            "Resolved",
            Tone::Resolved,
            format!(
                "{} in the last {window}. Had been firing since {}.",
                rule.counted(*value),
                local_time(*since, tz)
            ),
        ),
        Transition::NewEvents { count, since } => (
            "New events",
            Tone::New,
            format!("{} since {}.", rule.counted(*count), local_time(*since, tz)),
        ),
    };

    AlertItem {
        status,
        tone,
        name: rule.name.clone(),
        rule: rule.describe(),
        detail,
    }
}

/// "[ALERT] Site: Rule" for one item, "[ALERT] Site: 3 alerts" for more.
/// The tag is the most urgent item's: an alert outranks new events, which
/// outrank a resolution.
fn subject(website_name: &str, items: &[AlertItem]) -> String {
    let tag = items
        .iter()
        .map(|item| item.tone)
        .max()
        .unwrap_or(Tone::Resolved)
        .tag();

    match items {
        [only] => format!("[{tag}] {website_name}: {}", only.name),
        _ => format!("[{tag}] {website_name}: {} alerts", items.len()),
    }
}

/// `time` as shown in the email, such as `Dec 25, 12:05 EST`.
fn local_time(time: DateTime<Utc>, tz: Tz) -> String {
    time.with_timezone(&tz)
        .format("%b %-d, %H:%M %Z")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, tone: Tone) -> AlertItem {
        AlertItem {
            status: "",
            tone,
            name: name.to_string(),
            rule: String::new(),
            detail: String::new(),
        }
    }

    #[test]
    fn subject_names_a_single_alert() {
        assert_eq!(
            subject("Forge", &[item("Error spike", Tone::Firing)]),
            "[ALERT] Forge: Error spike"
        );
        assert_eq!(
            subject("Forge", &[item("Error spike", Tone::Resolved)]),
            "[RESOLVED] Forge: Error spike"
        );
        assert_eq!(
            subject("Forge", &[item("Child added", Tone::New)]),
            "[EVENT] Forge: Child added"
        );
    }

    #[test]
    fn subject_uses_the_most_urgent_tag() {
        assert_eq!(
            subject("Forge", &[item("a", Tone::Resolved), item("b", Tone::New)]),
            "[EVENT] Forge: 2 alerts"
        );
        assert_eq!(
            subject(
                "Forge",
                &[
                    item("a", Tone::Resolved),
                    item("b", Tone::Firing),
                    item("c", Tone::New)
                ]
            ),
            "[ALERT] Forge: 3 alerts"
        );
    }

    #[test]
    fn local_time_uses_the_website_timezone() {
        use chrono::TimeZone;
        let time = Utc.with_ymd_and_hms(2026, 12, 25, 17, 5, 0).unwrap();
        assert_eq!(
            local_time(time, chrono_tz::America::New_York),
            "Dec 25, 12:05 EST"
        );
    }
}
