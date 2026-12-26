use super::models::{Config, MAX_INGEST_DELAY_SECONDS};
use crate::error::{AppError, Result};
use tracing::warn;

#[cfg(test)]
use {
    crate::config::models::{
        AlertCheck, AlertRule, AlertTarget, AppConfig, Comparison, ReportType, SmtpConfig,
    },
    crate::WebsiteConfig,
};

/// Refuses settings the run could not work with, as
/// [`AppError::ConfigValidation`].
pub fn validate_config(config: &Config) -> Result<()> {
    check_config(config).map_err(|error| match error {
        AppError::Config(message) => AppError::ConfigValidation(message),
        other => other,
    })
}

fn check_config(config: &Config) -> Result<()> {
    // Validate SMTP configuration
    config.smtp.validate()?;

    // Validate website configurations
    if config.websites.is_empty() {
        return Err(AppError::Config("No websites configured".to_string()));
    }

    let mut has_enabled_websites = false;
    for (name, website) in &config.websites {
        if website.disabled {
            warn!("Website {} is disabled", name);
            continue;
        }
        has_enabled_websites = true;
        website.validate()?;
    }

    if !has_enabled_websites {
        return Err(AppError::Config("No enabled websites found".to_string()));
    }

    // Waiting longer than an hour before counting would make every alert
    // an hour late; a larger value is a mistake.
    if config.app.ingest_delay_seconds > u64::from(MAX_INGEST_DELAY_SECONDS) {
        return Err(AppError::Config(format!(
            "ingest_delay_seconds must be at most {MAX_INGEST_DELAY_SECONDS}"
        )));
    }

    // Validate max concurrent jobs
    if config.app.max_concurrent_jobs == 0 {
        return Err(AppError::Config(
            "max_concurrent_jobs must be greater than 0".to_string(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn create_test_config() -> Config {
        Config {
            smtp: SmtpConfig {
                host: "smtp.example.com".to_string(),
                port: 587,
                username: "test".to_string(),
                password: "password".to_string(),
                from: "test@example.com".to_string(),
                tls: true,
                timeout_seconds: 30,
                skip_tls_verify: false,
            },
            websites: {
                let mut map = HashMap::new();
                map.insert(
                    "test".to_string(),
                    WebsiteConfig {
                        id: "test-id".to_string(),
                        name: "Test Site".to_string(),
                        base_url: "https://analytics.example.com".to_string(),
                        username: Some("test".to_string()),
                        password: Some("password".to_string()),
                        api_key: None,
                        recipients: vec!["admin@example.com".to_string()],
                        alert_recipients: Vec::new(),
                        timezone: chrono_tz::UTC,
                        disabled: false,
                        alerts: Vec::new(),
                    },
                );
                map
            },
            app: AppConfig {
                debug: false,
                dry_run: false,
                max_concurrent_jobs: 4,
                report_type: ReportType::Daily,
                state_file: "state.json".into(),
                ingest_delay_seconds: 30,
            },
        }
    }

    #[test]
    fn test_valid_config() {
        let config = create_test_config();
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn test_smtp_validation() {
        let mut config = create_test_config();
        config.smtp.host = "".to_string();
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_website_validation() {
        let mut config = create_test_config();
        config.websites.get_mut("test").unwrap().base_url = "invalid-url".to_string();
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_timezone_validation() {
        let parse = |timezone: &str| {
            toml::from_str::<Config>(&format!(
                r#"
                    [smtp]
                    host = "smtp.example.com"
                    port = 587
                    username = "test"
                    password = "password"
                    from = "test@example.com"

                    [websites.test]
                    id = "test-id"
                    name = "Test Site"
                    base_url = "https://analytics.example.com"
                    recipients = ["admin@example.com"]
                    timezone = "{timezone}"
                "#
            ))
        };
        assert!(parse("Europe/Paris").is_ok());
        assert!(parse("Invalid/Timezone").is_err());
    }

    fn rule(name: &str) -> AlertRule {
        AlertRule {
            name: name.to_string(),
            target: AlertTarget::Event("client-error".to_string()),
            check: AlertCheck::Threshold {
                comparison: Comparison::Above,
                threshold: 10,
                window: chrono::Duration::minutes(15),
                repeat: None,
                notify_resolved: true,
            },
        }
    }

    #[test]
    fn test_api_key_replaces_username_and_password() {
        let mut config = create_test_config();
        let website = config.websites.get_mut("test").unwrap();
        website.username = None;
        website.password = None;
        website.api_key = Some("umami_abc".to_string());
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn test_api_key_and_password_together_are_refused() {
        let mut config = create_test_config();
        config.websites.get_mut("test").unwrap().api_key = Some("umami_abc".to_string());
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_api_key_must_look_like_one() {
        let mut config = create_test_config();
        let website = config.websites.get_mut("test").unwrap();
        website.username = None;
        website.password = None;
        website.api_key = Some("not-a-key".to_string());
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_missing_credentials_are_refused() {
        let mut config = create_test_config();
        let website = config.websites.get_mut("test").unwrap();
        website.password = None;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_duplicate_alert_names_are_refused() {
        let mut config = create_test_config();
        config.websites.get_mut("test").unwrap().alerts = vec![rule("Errors"), rule("Errors")];
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_invalid_alert_recipient_is_refused() {
        let mut config = create_test_config();
        config.websites.get_mut("test").unwrap().alerts = vec![rule("Errors")];
        for recipients in [
            vec!["nobody"],
            vec!["Bad <no-at>"],
            vec!["oncall@example.com", "oncall@example.com"],
        ] {
            config.websites.get_mut("test").unwrap().alert_recipients =
                recipients.iter().map(ToString::to_string).collect();
            assert!(
                validate_config(&config).is_err(),
                "recipients passed: {recipients:?}"
            );
        }
    }

    #[test]
    fn test_duplicate_report_recipient_is_refused_only_with_alert_rules() {
        let mut config = create_test_config();
        let website = config.websites.get_mut("test").unwrap();
        website.recipients = vec!["admin@example.com".to_string(); 2];
        assert!(validate_config(&config).is_ok());
        config.websites.get_mut("test").unwrap().alerts = vec![rule("Errors")];
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_alert_recipients_default_to_report_recipients() {
        let mut config = create_test_config();
        let website = config.websites.get_mut("test").unwrap();
        assert_eq!(website.alert_recipients(), ["admin@example.com"]);
        website.alert_recipients = vec!["oncall@example.com".to_string()];
        assert_eq!(website.alert_recipients(), ["oncall@example.com"]);
    }

    #[test]
    fn test_sample_config_parses_and_validates() {
        let config: Config =
            toml::from_str(include_str!("../../config.sample.toml")).expect("sample parses");
        let example = &config.websites["example"];
        assert!(!example.alerts.is_empty());
        validate_config(&config).expect("sample is valid");
    }

    #[test]
    fn test_ingest_delay_is_bounded() {
        let mut config = create_test_config();
        assert_eq!(
            AppConfig::default().ingest_delay(),
            chrono::Duration::seconds(30)
        );
        let max = u64::from(MAX_INGEST_DELAY_SECONDS);
        config.app.ingest_delay_seconds = max;
        assert!(validate_config(&config).is_ok());
        config.app.ingest_delay_seconds = max + 1;
        assert!(validate_config(&config).is_err());
        assert_eq!(config.app.ingest_delay(), chrono::Duration::seconds(3600));
    }

    #[test]
    fn test_unknown_alert_setting_is_a_parse_error() {
        let toml = r#"
            name = "x"
            metric = "event"
            event = "e"
            condition = "above"
            treshold = 3
            window_minutes = 5
        "#;
        assert!(toml::from_str::<AlertRule>(toml).is_err());
    }
}
