use clap::{Parser, ValueEnum};
use futures::stream::{self, StreamExt};
use handlebars::Handlebars;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tracing::{debug, error, info, warn, Level};

mod alerts;
mod api;
mod config;
mod error;
mod mailer;
mod report;

use crate::{
    alerts::{AlertRunner, AlertState, StateLock, ALERT_TEMPLATE},
    api::UmamiClient,
    config::{models::WebsiteAuth, validation::validate_config, Config, WebsiteConfig},
    error::{AppError, Result},
    mailer::Mailer,
    report::generator::ReportGenerator,
};

#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
    report_generator: Arc<ReportGenerator>,
    mailer: Mailer,
    semaphore: Arc<Semaphore>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// Email each website's analytics report (`report_type`).
    Report,
    /// Check each website's `alerts` rules and email what changed.
    /// Run it often, e.g. every 5 minutes from cron.
    Alerts,
}

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Path to the configuration file
    #[arg(short, long, default_value = "config.toml")]
    config: PathBuf,

    /// What to do this run
    #[arg(short, long, value_enum, default_value_t = Mode::Report)]
    mode: Mode,
}

/// Errors are printed with `Display`. Returning them from `main` would print
/// their `Debug` form, which is not written for the user.
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {}", e.to_string().trim_end());
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let args = Args::parse();

    // Check if config file exists
    if !args.config.exists() {
        return Err(format!("Config file not found: {}", args.config.display()).into());
    }
    // Load configuration
    let config = Config::load(&args.config).await?;
    validate_config(&config)?;
    let max_concurrent_jobs = config.app.max_concurrent_jobs;

    let log_level = if config.app.debug {
        Level::DEBUG
    } else {
        Level::INFO
    };

    // Initialize logging
    tracing_subscriber::fmt()
        .with_max_level(log_level)
        .with_file(true)
        .with_line_number(true)
        .with_thread_ids(true)
        .with_target(false)
        .init();

    info!("Starting umami-alerts ({:?} mode)", args.mode);
    debug!("Debug mode enabled");

    let mailer = Mailer::new(&config.smtp, config.app.dry_run)?;

    if args.mode == Mode::Alerts {
        let state_path = resolve_state_path(&args.config, &config.app.state_file);
        return run_alerts(config, mailer, &state_path).await;
    }

    debug!("Report type: {:?}", config.app.report_type);

    config::load_country_map().await?;
    info!("Loaded country mappings");

    // Initialize template engine
    let mut handlebars = template_registry()?;
    handlebars.register_template_string(
        "email",
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/templates/email.html")),
    )?;
    handlebars.register_helper("formatNumber", Box::new(report::helpers::format_number));
    handlebars.register_helper("percentage", Box::new(report::helpers::percentage));
    handlebars.register_helper("formatFloat", Box::new(report::helpers::format_float));
    handlebars.set_strict_mode(false);
    handlebars::handlebars_helper!(sub: |x:f64, y:f64| x - y);
    handlebars.register_helper("sub", Box::new(sub));
    let handlebars = Arc::new(handlebars);

    // Create application state
    let state = AppState {
        config: Arc::new(config),
        report_generator: Arc::new(ReportGenerator::new(handlebars)),
        mailer,
        semaphore: Arc::new(Semaphore::new(max_concurrent_jobs)),
    };

    // Process all enabled websites concurrently
    let results = stream::iter(state.config.enabled_websites())
        .map(|(name, website)| {
            let state = state.clone();
            async move {
                let _permit = state.semaphore.acquire().await.unwrap();
                match process_website(&state, name, website).await {
                    Ok(_) => Ok(name.to_string()),
                    Err(e) => Err((name.to_string(), e)),
                }
            }
        })
        .buffer_unordered(max_concurrent_jobs)
        .collect::<Vec<_>>()
        .await;

    // Report results
    let (successes, failures): (Vec<_>, Vec<_>) = results.into_iter().partition(|r| r.is_ok());

    info!(
        "Processing complete. {} succeeded, {} failed",
        successes.len(),
        failures.len()
    );

    if !failures.is_empty() {
        let mut failed_sites = Vec::new();
        for (name, e) in failures.iter().filter_map(|r| r.as_ref().err()) {
            error!("Report for website {} failed: {}", name, e);
            failed_sites.push(name.as_str());
        }
        error!("Failed websites: {}", failed_sites.join(", "));
        return Err(AppError::task(format!(
            "Failed to process {} websites",
            failures.len()
        )));
    }

    Ok(())
}

async fn process_website(state: &AppState, site_name: &str, website: &WebsiteConfig) -> Result<()> {
    info!("Processing website: {}", site_name);

    let (client, token) = connect(website).await?;

    // Generate and send report
    state
        .report_generator
        .generate_and_send(
            &client,
            website,
            &state.config.app.report_type,
            &state.mailer,
            &token,
        )
        .await?;

    Ok(())
}

/// An API client for the website's Umami, and the bearer token to use.
async fn connect(website: &WebsiteConfig) -> Result<(UmamiClient, String)> {
    let client = UmamiClient::new(website.base_url.clone())?;
    let token = match website.auth()? {
        WebsiteAuth::ApiKey(key) => key.to_string(),
        WebsiteAuth::Login { username, password } => {
            client.authenticate(username, password).await?
        }
    };
    Ok((client, token))
}

/// A template registry holding what both emails share: the `base_styles`
/// partial.
fn template_registry() -> Result<Handlebars<'static>> {
    let mut handlebars = Handlebars::new();
    handlebars.register_partial(
        "base_styles",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/templates/base_styles.css"
        )),
    )?;
    Ok(handlebars)
}

/// A relative `state_file` is relative to the config file, so the run does
/// not depend on the directory cron starts it in.
fn resolve_state_path(config_path: &Path, state_file: &Path) -> PathBuf {
    if state_file.is_absolute() {
        return state_file.to_path_buf();
    }
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(state_file)
}

async fn run_alerts(config: Config, mailer: Mailer, state_path: &Path) -> Result<()> {
    let Some(_lock) = StateLock::try_acquire(state_path)? else {
        warn!(
            "Another alerts run holds the lock beside {}; skipping this run",
            state_path.display()
        );
        return Ok(());
    };

    let mut handlebars = template_registry()?;
    handlebars.register_template_string(
        ALERT_TEMPLATE,
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/templates/alert.html")),
    )?;
    handlebars.set_strict_mode(true);

    let runner = AlertRunner::new(Arc::new(handlebars), mailer, config.app.ingest_delay());

    let mut state = AlertState::load(state_path)?;
    let now = chrono::Utc::now();

    let websites: Vec<_> = config
        .enabled_websites()
        .filter(|(_, website)| !website.alerts.is_empty())
        .collect();
    if websites.is_empty() {
        warn!("No enabled website has alerts configured");
    }

    let previous = state.websites.clone();
    let results = stream::iter(websites.iter().copied())
        .map(|(key, website)| {
            let runner = runner.clone();
            let previous = previous.get(key).cloned().unwrap_or_default();
            async move {
                let result = async {
                    let (client, token) = connect(website).await?;
                    Ok::<_, AppError>(runner.run(&client, &token, website, &previous, now).await)
                }
                .await;
                (key.clone(), result)
            }
        })
        .buffer_unordered(config.app.max_concurrent_jobs)
        .collect::<Vec<_>>()
        .await;

    // Forget websites that are gone, disabled or have no alerts left.
    // A website that could not be signed in to keeps its previous state.
    state
        .websites
        .retain(|key, _| websites.iter().any(|(k, _)| *k == key));

    let mut failed = Vec::new();
    for (key, result) in results {
        match result {
            Ok(run) => {
                for failure in &run.failures {
                    error!("Alerts for website {}: {}", key, failure);
                }
                if !run.failures.is_empty() {
                    failed.push(key.clone());
                }
                state.websites.insert(key, run.state);
            }
            Err(e) => {
                error!("Alerts for website {} failed: {}", key, e);
                failed.push(key);
            }
        }
    }

    if config.app.dry_run {
        info!("Dry run, not saving alert state");
    } else {
        state.save(state_path)?;
    }

    if failed.is_empty() {
        info!("Alerts checked for {} websites", websites.len());
        Ok(())
    } else {
        Err(AppError::task(format!(
            "Alerts failed for {} websites: {}",
            failed.len(),
            failed.join(", ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_state_file_is_beside_the_config() {
        assert_eq!(
            resolve_state_path(Path::new("/etc/umami/config.toml"), Path::new("state.json")),
            PathBuf::from("/etc/umami/state.json")
        );
        assert_eq!(
            resolve_state_path(Path::new("config.toml"), Path::new("state.json")),
            PathBuf::from("state.json")
        );
    }

    #[test]
    fn absolute_state_file_is_kept() {
        assert_eq!(
            resolve_state_path(
                Path::new("/etc/umami/config.toml"),
                Path::new("/var/lib/s.json")
            ),
            PathBuf::from("/var/lib/s.json")
        );
    }
}
