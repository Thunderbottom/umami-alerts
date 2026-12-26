use lettre::message::Mailbox;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use tokio::fs;
use url::Url;

use crate::error::{AppError, Result};

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub smtp: SmtpConfig,
    pub websites: HashMap<String, WebsiteConfig>,
    #[serde(default)]
    pub app: AppConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    #[serde(default)]
    pub debug: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_max_concurrent_jobs")]
    pub max_concurrent_jobs: usize,
    #[serde(default = "default_report_type")]
    pub report_type: ReportType,
    /// Where `--mode alerts` remembers which alerts are firing between runs.
    /// A relative path is resolved against the config file's directory.
    #[serde(default = "default_state_file")]
    pub state_file: PathBuf,
    /// Alert windows end this many seconds before "now", so an event that
    /// Umami is still writing is counted by the next run, not missed.
    #[serde(default = "default_ingest_delay_seconds")]
    pub ingest_delay_seconds: u64,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ReportType {
    Daily,
    Weekly,
    Monthly,
}

impl fmt::Display for ReportType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ReportType::Daily => write!(f, "Daily"),
            ReportType::Weekly => write!(f, "Weekly"),
            ReportType::Monthly => write!(f, "Monthly"),
        }
    }
}

fn default_max_concurrent_jobs() -> usize {
    4
}

fn default_report_type() -> ReportType {
    ReportType::Daily
}

fn default_state_file() -> PathBuf {
    PathBuf::from("umami-alerts-state.json")
}

fn default_ingest_delay_seconds() -> u64 {
    30
}

/// The largest accepted `ingest_delay_seconds`. Waiting longer than an hour
/// before counting would make every alert an hour late.
pub const MAX_INGEST_DELAY_SECONDS: u16 = 3600;

impl AppConfig {
    /// `ingest_delay_seconds` as a duration. Validation refuses values above
    /// [`MAX_INGEST_DELAY_SECONDS`]; a larger one is read as that maximum.
    pub fn ingest_delay(&self) -> chrono::Duration {
        let seconds = u16::try_from(self.ingest_delay_seconds)
            .map_or(MAX_INGEST_DELAY_SECONDS, |seconds| {
                seconds.min(MAX_INGEST_DELAY_SECONDS)
            });
        chrono::Duration::seconds(i64::from(seconds))
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            debug: false,
            dry_run: false,
            max_concurrent_jobs: default_max_concurrent_jobs(),
            report_type: default_report_type(),
            state_file: default_state_file(),
            ingest_delay_seconds: default_ingest_delay_seconds(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub from: String,
    #[serde(default = "default_tls")]
    pub tls: bool,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub skip_tls_verify: bool,
}

fn default_timeout() -> u64 {
    30
}

fn default_tls() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebsiteConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    /// Log in with a username and password, or set `api_key` instead.
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// An Umami API key (`umami_...`, Umami v3.5+, self-hosted only).
    #[serde(default)]
    pub api_key: Option<String>,
    pub recipients: Vec<String>,
    /// Who receives alerts. Empty means the report `recipients`.
    #[serde(default)]
    pub alert_recipients: Vec<String>,
    /// An IANA timezone name, such as `Europe/Paris`. Defaults to UTC.
    #[serde(default = "default_timezone")]
    pub timezone: chrono_tz::Tz,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub alerts: Vec<AlertRule>,
}

/// How the tool signs in to Umami for one website.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WebsiteAuth<'a> {
    ApiKey(&'a str),
    Login {
        username: &'a str,
        password: &'a str,
    },
}

/// What an alert rule counts.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AlertMetric {
    /// A named custom event (`umami.track("name")`); set `event`.
    Event,
    Pageviews,
    Visitors,
    Visits,
}

/// When an alert rule fires.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AlertCondition {
    /// The count in the last `window_minutes` is greater than `threshold`.
    Above,
    /// The count in the last `window_minutes` is less than `threshold`.
    Below,
    /// The event happened since the previous run (one email per run that
    /// saw any). Only for `metric = "event"`.
    New,
}

/// One `[[websites.<name>.alerts]]` entry, as written in the config file.
/// Parsing turns it into an [`AlertRule`], which refuses invalid settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertRuleConfig {
    /// Shown in the email and used to remember the alert's state between
    /// runs, so it must be unique within the website.
    name: String,
    metric: AlertMetric,
    /// The custom event name, for `metric = "event"` only.
    #[serde(default)]
    event: Option<String>,
    condition: AlertCondition,
    #[serde(default)]
    threshold: Option<u64>,
    #[serde(default)]
    window_minutes: Option<u32>,
    /// While still firing, email again every this many minutes. 0 (the
    /// default) emails once when it starts firing.
    #[serde(default)]
    repeat_minutes: u32,
    /// Email when the alert stops firing. Defaults to true.
    #[serde(default = "default_true")]
    notify_resolved: bool,
}

fn default_true() -> bool {
    true
}

/// Above or below a threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Above,
    Below,
}

impl Comparison {
    pub fn is_breached(self, value: u64, threshold: u64) -> bool {
        match self {
            Comparison::Above => value > threshold,
            Comparison::Below => value < threshold,
        }
    }
}

impl fmt::Display for Comparison {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Comparison::Above => write!(f, "above"),
            Comparison::Below => write!(f, "below"),
        }
    }
}

/// A validated alert rule: only the settings that apply to its condition.
#[derive(Debug, Clone, PartialEq)]
pub enum AlertCheck {
    Threshold {
        comparison: Comparison,
        threshold: u64,
        window: chrono::Duration,
        /// `None`: email once per firing.
        repeat: Option<chrono::Duration>,
        notify_resolved: bool,
    },
    New,
}

/// What a rule counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertTarget {
    /// A named custom event.
    Event(String),
    Pageviews,
    Visitors,
    Visits,
}

impl AlertTarget {
    /// The `metric` setting that selects this target.
    pub fn metric_name(&self) -> &'static str {
        match self {
            AlertTarget::Event(_) => "event",
            AlertTarget::Pageviews => "pageviews",
            AlertTarget::Visitors => "visitors",
            AlertTarget::Visits => "visits",
        }
    }
}

/// A validated alert rule. It is parsed straight into this form, so a rule
/// that exists is a valid one.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(try_from = "AlertRuleConfig")]
pub struct AlertRule {
    /// Shown in the email and used to remember the alert's state between
    /// runs, so it must be unique within the website.
    pub name: String,
    pub target: AlertTarget,
    pub check: AlertCheck,
}

impl TryFrom<AlertRuleConfig> for AlertRule {
    type Error = String;

    /// Validates the rule. Settings that do not apply to the condition are
    /// refused rather than ignored, so a rule never silently behaves
    /// differently from how it reads.
    fn try_from(config: AlertRuleConfig) -> std::result::Result<Self, Self::Error> {
        let fail = |message: &str| Err(format!("Alert \"{}\": {message}", config.name));

        if config.name.trim().is_empty() {
            return Err("Alert name cannot be empty".to_string());
        }

        let target = match (config.metric, &config.event) {
            (AlertMetric::Event, None) => return fail("metric \"event\" needs `event`"),
            (AlertMetric::Event, Some(event)) if event.trim().is_empty() => {
                return fail("`event` cannot be empty")
            }
            (AlertMetric::Event, Some(event)) => AlertTarget::Event(event.clone()),
            (_, Some(_)) => return fail("`event` is only for metric \"event\""),
            (AlertMetric::Pageviews, None) => AlertTarget::Pageviews,
            (AlertMetric::Visitors, None) => AlertTarget::Visitors,
            (AlertMetric::Visits, None) => AlertTarget::Visits,
        };

        let check = match config.condition {
            AlertCondition::New => {
                if config.metric != AlertMetric::Event {
                    return fail("condition \"new\" is only for metric \"event\"");
                }
                if config.threshold.is_some()
                    || config.window_minutes.is_some()
                    || config.repeat_minutes != 0
                    || !config.notify_resolved
                {
                    return fail(
                        "condition \"new\" takes no threshold, window_minutes, \
                         repeat_minutes or notify_resolved",
                    );
                }
                AlertCheck::New
            }
            AlertCondition::Above | AlertCondition::Below => {
                let comparison = if config.condition == AlertCondition::Above {
                    Comparison::Above
                } else {
                    Comparison::Below
                };
                let Some(threshold) = config.threshold else {
                    return fail("needs `threshold`");
                };
                if comparison == Comparison::Below && threshold == 0 {
                    return fail("\"below\" with threshold 0 can never fire");
                }
                let window_minutes = match config.window_minutes {
                    Some(0) | None => return fail("needs `window_minutes` greater than 0"),
                    Some(minutes) => minutes,
                };
                AlertCheck::Threshold {
                    comparison,
                    threshold,
                    window: chrono::Duration::minutes(i64::from(window_minutes)),
                    repeat: (config.repeat_minutes > 0)
                        .then(|| chrono::Duration::minutes(i64::from(config.repeat_minutes))),
                    notify_resolved: config.notify_resolved,
                }
            }
        };

        Ok(AlertRule {
            name: config.name,
            target,
            check,
        })
    }
}

impl AlertRule {
    /// What the rule measures and when it fires, without the name or the
    /// email settings. Saved with the rule's state: if it changes, the old
    /// state no longer applies and the rule starts fresh.
    pub fn fingerprint(&self) -> String {
        let event = match &self.target {
            AlertTarget::Event(event) => event.as_str(),
            _ => "",
        };
        let (condition, threshold, window) = match self.check {
            AlertCheck::Threshold {
                comparison,
                threshold,
                window,
                ..
            } => {
                let condition = match comparison {
                    Comparison::Above => "Above",
                    Comparison::Below => "Below",
                };
                (
                    condition,
                    threshold.to_string(),
                    window.num_minutes().to_string(),
                )
            }
            AlertCheck::New => ("New", String::new(), String::new()),
        };
        format!(
            "{}|{event}|{condition}|{threshold}|{window}",
            self.target.metric_name()
        )
    }

    /// A one-line description, such as `"client-error" events above 10 in
    /// 15 minutes` or `visitors below 1 in 6 hours`.
    pub fn describe(&self) -> String {
        match self.check {
            AlertCheck::Threshold {
                comparison,
                threshold,
                window,
                ..
            } => format!(
                "{} {comparison} {threshold} in {}",
                self.noun(2),
                duration_phrase(window)
            ),
            AlertCheck::New => format!("any new {}", self.noun(1)),
        }
    }

    /// `count` of what the rule measures: `1 visitor`, `3 pageviews`,
    /// `2 "child-added" events`.
    pub fn counted(&self, count: u64) -> String {
        format!("{count} {}", self.noun(count))
    }

    /// What the rule measures, singular or plural to suit `count`.
    fn noun(&self, count: u64) -> String {
        let plural = if count == 1 { "" } else { "s" };
        match &self.target {
            AlertTarget::Event(event) => format!("\"{event}\" event{plural}"),
            AlertTarget::Pageviews => format!("pageview{plural}"),
            AlertTarget::Visitors => format!("visitor{plural}"),
            AlertTarget::Visits => format!("visit{plural}"),
        }
    }
}

/// `1 minute`, `15 minutes`, `1 hour`, `6 hours`, `90 minutes`.
pub fn duration_phrase(duration: chrono::Duration) -> String {
    let minutes = duration.num_minutes();
    let (amount, unit) = if minutes > 0 && minutes % 60 == 0 {
        (minutes / 60, "hour")
    } else {
        (minutes, "minute")
    };
    let plural = if amount == 1 { "" } else { "s" };
    format!("{amount} {unit}{plural}")
}

fn default_timezone() -> chrono_tz::Tz {
    chrono_tz::UTC
}

impl Config {
    /// Load configuration from a TOML file
    pub async fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path).await?;
        let config = toml::from_str(&content).map_err(|e| AppError::toml(&content, &e))?;
        tracing::info!("Configuration loaded successfully");
        Ok(config)
    }

    /// Get all enabled websites
    pub fn enabled_websites(&self) -> impl Iterator<Item = (&String, &WebsiteConfig)> {
        self.websites.iter().filter(|(_, config)| !config.disabled)
    }
}

impl SmtpConfig {
    /// Validate SMTP configuration
    pub fn validate(&self) -> Result<()> {
        if self.host.is_empty() {
            return Err(AppError::Config("SMTP host cannot be empty".to_string()));
        }

        if self.port == 0 {
            return Err(AppError::Config("Invalid SMTP port".to_string()));
        }

        if self.username.is_empty() {
            return Err(AppError::Config(
                "SMTP username cannot be empty".to_string(),
            ));
        }

        if self.password.is_empty() {
            return Err(AppError::Config(
                "SMTP password cannot be empty".to_string(),
            ));
        }

        if !self.from.contains('@') {
            return Err(AppError::Config("Invalid SMTP from address".to_string()));
        }

        Ok(())
    }
}

impl WebsiteConfig {
    /// How to sign in: an API key, or a username and password (not both).
    pub fn auth(&self) -> Result<WebsiteAuth<'_>> {
        fn present(value: &Option<String>) -> Option<&str> {
            value.as_deref().filter(|v| !v.is_empty())
        }

        match (
            present(&self.api_key),
            present(&self.username),
            present(&self.password),
        ) {
            (Some(key), None, None) => {
                if key.starts_with("umami_") {
                    Ok(WebsiteAuth::ApiKey(key))
                } else {
                    Err(AppError::Config(
                        "api_key must be an Umami API key (it starts with umami_)".to_string(),
                    ))
                }
            }
            (None, Some(username), Some(password)) => Ok(WebsiteAuth::Login { username, password }),
            (Some(_), _, _) => Err(AppError::Config(
                "Set either api_key, or username and password, not both".to_string(),
            )),
            (None, None, None) => Err(AppError::Config(
                "Set api_key, or username and password".to_string(),
            )),
            (None, None, Some(_)) => Err(AppError::Config("Username cannot be empty".to_string())),
            (None, Some(_), None) => Err(AppError::Config("Password cannot be empty".to_string())),
        }
    }

    /// Who receives this website's alerts.
    pub fn alert_recipients(&self) -> &[String] {
        if self.alert_recipients.is_empty() {
            &self.recipients
        } else {
            &self.alert_recipients
        }
    }

    /// Validate website configuration
    pub fn validate(&self) -> Result<()> {
        if self.id.is_empty() {
            return Err(AppError::Config("Website ID cannot be empty".to_string()));
        }

        if self.name.is_empty() {
            return Err(AppError::Config("Website name cannot be empty".to_string()));
        }

        // Validate base URL
        Url::parse(&self.base_url)
            .map_err(|e| AppError::Config(format!("Invalid base URL {}: {}", self.base_url, e)))?;

        self.auth()?;

        if self.recipients.is_empty() {
            return Err(AppError::Config(
                "At least one recipient is required".to_string(),
            ));
        }

        // Validate email addresses
        for recipient in self.recipients.iter().chain(&self.alert_recipients) {
            if recipient.parse::<Mailbox>().is_err() {
                return Err(AppError::Config(format!(
                    "Invalid email address: {recipient}"
                )));
            }
        }

        // Alert state is kept per recipient address, so with alert rules each
        // is listed once. Without rules no state is kept.
        if !self.alerts.is_empty() {
            let mut listed = HashSet::new();
            for recipient in self.alert_recipients() {
                if !listed.insert(recipient.as_str()) {
                    return Err(AppError::Config(format!(
                        "Recipient {recipient} is listed twice for website {} alerts",
                        self.name
                    )));
                }
            }
        }

        let mut names = HashSet::new();
        for rule in &self.alerts {
            if !names.insert(rule.name.as_str()) {
                return Err(AppError::Config(format!(
                    "Alert name \"{}\" is used twice in website {}",
                    rule.name, self.name
                )));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(target: AlertTarget, check: AlertCheck) -> AlertRule {
        AlertRule {
            name: "r".to_string(),
            target,
            check,
        }
    }

    fn event(name: &str) -> AlertTarget {
        AlertTarget::Event(name.to_string())
    }

    fn threshold(comparison: Comparison, threshold: u64, window_minutes: i64) -> AlertCheck {
        AlertCheck::Threshold {
            comparison,
            threshold,
            window: chrono::Duration::minutes(window_minutes),
            repeat: None,
            notify_resolved: true,
        }
    }

    #[test]
    fn describes_rules_in_plain_words() {
        assert_eq!(
            rule(event("client-error"), threshold(Comparison::Above, 10, 15)).describe(),
            "\"client-error\" events above 10 in 15 minutes"
        );
        assert_eq!(
            rule(event("child-added"), AlertCheck::New).describe(),
            "any new \"child-added\" event"
        );
        let no_traffic = rule(AlertTarget::Visitors, threshold(Comparison::Below, 1, 360));
        assert_eq!(no_traffic.describe(), "visitors below 1 in 6 hours");
    }

    #[test]
    fn counts_are_pluralized() {
        let visitors = rule(AlertTarget::Visitors, threshold(Comparison::Below, 10, 15));
        assert_eq!(visitors.counted(1), "1 visitor");
        assert_eq!(visitors.counted(0), "0 visitors");
        let signup = rule(event("signup"), AlertCheck::New);
        assert_eq!(signup.counted(1), "1 \"signup\" event");
        assert_eq!(signup.counted(2), "2 \"signup\" events");
    }

    #[test]
    fn valid_rules_parse_into_their_target_and_check() {
        for (toml, target, check) in [
            (
                r#"
                    name = "Errors"
                    metric = "event"
                    event = "client-error"
                    condition = "above"
                    threshold = 10
                    window_minutes = 15
                "#,
                event("client-error"),
                threshold(Comparison::Above, 10, 15),
            ),
            (
                r#"
                    name = "Child added"
                    metric = "event"
                    event = "child-added"
                    condition = "new"
                "#,
                event("child-added"),
                AlertCheck::New,
            ),
            (
                r#"
                    name = "No traffic"
                    metric = "visitors"
                    condition = "below"
                    threshold = 1
                    window_minutes = 360
                "#,
                AlertTarget::Visitors,
                threshold(Comparison::Below, 1, 360),
            ),
        ] {
            let parsed: AlertRule = toml::from_str(toml).expect("rule is valid");
            assert_eq!(parsed.target, target, "{}", parsed.name);
            assert_eq!(parsed.check, check, "{}", parsed.name);
        }
    }

    #[test]
    fn rule_parse_errors_are_refused() {
        for toml in [
            // An event rule without `event`.
            r#"
                name = "a"
                metric = "event"
                condition = "above"
                threshold = 10
                window_minutes = 15
            "#,
            // `event` on a traffic metric.
            r#"
                name = "b"
                metric = "pageviews"
                event = "client-error"
                condition = "above"
                threshold = 10
                window_minutes = 15
            "#,
            // No threshold.
            r#"
                name = "c"
                metric = "event"
                event = "client-error"
                condition = "above"
                window_minutes = 15
            "#,
            // A zero window.
            r#"
                name = "d"
                metric = "event"
                event = "client-error"
                condition = "above"
                threshold = 10
                window_minutes = 0
            "#,
            // "below 0" can never fire.
            r#"
                name = "e"
                metric = "event"
                event = "client-error"
                condition = "below"
                threshold = 0
                window_minutes = 15
            "#,
            // "new" on a traffic metric.
            r#"
                name = "f"
                metric = "visitors"
                condition = "new"
            "#,
            // "new" with a window.
            r#"
                name = "g"
                metric = "event"
                event = "client-error"
                condition = "new"
                window_minutes = 15
            "#,
            // A blank name.
            r#"
                name = " "
                metric = "event"
                event = "client-error"
                condition = "above"
                threshold = 10
                window_minutes = 15
            "#,
        ] {
            assert!(
                toml::from_str::<AlertRule>(toml).is_err(),
                "rule parsed: {toml}"
            );
        }
    }

    #[test]
    fn durations_read_naturally() {
        let minutes = chrono::Duration::minutes;
        assert_eq!(duration_phrase(minutes(1)), "1 minute");
        assert_eq!(duration_phrase(minutes(15)), "15 minutes");
        assert_eq!(duration_phrase(minutes(60)), "1 hour");
        assert_eq!(duration_phrase(minutes(360)), "6 hours");
        assert_eq!(duration_phrase(minutes(90)), "90 minutes");
    }
}
