use chrono::{DateTime, Datelike, TimeZone, Utc};
use chrono_tz::Tz;
use handlebars::Handlebars;
use std::sync::Arc;
use tracing::{debug, error, info, warn};

use super::{helpers, models::ReportData};
use crate::{
    api::client::UmamiClient,
    api::models::MetricValue,
    config::models::{ReportType, WebsiteConfig},
    error::{AppError, Result},
    mailer::Mailer,
};

#[derive(Debug)]
struct TimeRange {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    label: String,
}

#[derive(Clone)]
pub struct ReportGenerator {
    template: Arc<Handlebars<'static>>,
}

impl ReportGenerator {
    pub fn new(template: Arc<Handlebars<'static>>) -> Self {
        Self { template }
    }

    pub async fn generate_and_send(
        &self,
        client: &UmamiClient,
        website: &WebsiteConfig,
        report_type: &ReportType,
        mailer: &Mailer,
        token: &str,
    ) -> Result<()> {
        info!("Generating report for website: {}", website.name);

        let time_range = self.calculate_time_range(website.timezone, report_type);
        let report_data = self
            .fetch_report_data(client, website, token, time_range, report_type)
            .await?;
        let html = self.render_report(&report_data)?;

        mailer
            .send_html(
                &website.recipients,
                &format!(
                    "{} Analytics Report - {} - {}",
                    report_type, website.name, report_data.date
                ),
                &html,
            )
            .await?;

        info!("Successfully sent report for website: {}", website.name);
        Ok(())
    }

    /// The period a report covers: yesterday, the seven days ending
    /// yesterday, or the previous calendar month, in the website's timezone.
    fn calculate_time_range(&self, tz: Tz, report_type: &ReportType) -> TimeRange {
        let now = Utc::now().with_timezone(&tz);
        let yesterday = now - chrono::Duration::days(1);

        let (start, end, label) = match report_type {
            ReportType::Daily => {
                debug!(
                    "Calculating daily report for {}",
                    yesterday.format("%Y-%m-%d")
                );
                let start_local = tz
                    .with_ymd_and_hms(
                        yesterday.year(),
                        yesterday.month(),
                        yesterday.day(),
                        0,
                        0,
                        0,
                    )
                    .unwrap();
                let end_local =
                    start_local + chrono::Duration::days(1) - chrono::Duration::seconds(1);
                let label = yesterday.format("%B %d, %Y").to_string();
                (
                    start_local.with_timezone(&Utc),
                    end_local.with_timezone(&Utc),
                    label,
                )
            }
            ReportType::Weekly => {
                debug!(
                    "Calculating weekly report ending: {}",
                    yesterday.format("%Y-%m-%d")
                );
                let end_local = tz
                    .with_ymd_and_hms(
                        yesterday.year(),
                        yesterday.month(),
                        yesterday.day(),
                        23,
                        59,
                        59,
                    )
                    .unwrap();
                let start_local =
                    end_local - chrono::Duration::days(7) + chrono::Duration::seconds(1);
                let label = format!(
                    "{} \u{2013} {}",
                    start_local.format("%B %d"),
                    end_local.format("%B %d, %Y")
                );
                (
                    start_local.with_timezone(&Utc),
                    end_local.with_timezone(&Utc),
                    label,
                )
            }
            ReportType::Monthly => {
                // Previous calendar month: first day 00:00:00 through last day 23:59:59
                let first_of_this_month = tz
                    .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
                    .unwrap();
                let last_of_prev_month = first_of_this_month - chrono::Duration::seconds(1);
                let first_of_prev_month = tz
                    .with_ymd_and_hms(
                        last_of_prev_month.year(),
                        last_of_prev_month.month(),
                        1,
                        0,
                        0,
                        0,
                    )
                    .unwrap();
                let label = last_of_prev_month.format("%B %Y").to_string();
                debug!("Calculating monthly report for {}", label);
                (
                    first_of_prev_month.with_timezone(&Utc),
                    last_of_prev_month.with_timezone(&Utc),
                    label,
                )
            }
        };

        debug!("Time range: {} to {}", start, end);
        TimeRange { start, end, label }
    }

    /// Fetches everything the report shows. A failed custom events request
    /// does not fail the report: it is logged and `events_unavailable` is set.
    /// Any other failed request is returned as an error.
    async fn fetch_report_data(
        &self,
        client: &UmamiClient,
        website: &WebsiteConfig,
        token: &str,
        time_range: TimeRange,
        report_type: &ReportType,
    ) -> Result<ReportData> {
        debug!(
            "Fetching metrics for time range: {} to {}",
            time_range.start, time_range.end
        );

        let start_at = time_range.start.timestamp_millis();
        let end_at = time_range.end.timestamp_millis();

        let (core, events) = tokio::join!(
            async {
                tokio::try_join!(
                    client.get_stats(token, &website.id, start_at, end_at),
                    client.get_metrics(token, &website.id, "path", start_at, end_at, 10),
                    client.get_metrics(token, &website.id, "country", start_at, end_at, 10),
                    client.get_metrics(token, &website.id, "browser", start_at, end_at, 5),
                    client.get_metrics(token, &website.id, "device", start_at, end_at, 5),
                    client.get_metrics(token, &website.id, "referrer", start_at, end_at, 5),
                )
            },
            client.get_metrics(token, &website.id, "event", start_at, end_at, 10),
        );
        let (stats, pages, countries, browsers, devices, referrers) = core?;
        let (events, events_unavailable) = match events {
            Ok(events) => (events, false),
            Err(e) => {
                warn!("Custom events unavailable for {}: {e}", website.name);
                (Vec::new(), true)
            }
        };

        let bounce_rate = MetricValue {
            value: if stats.visits > 0.0 {
                (stats.bounces / stats.visits * 100.0).min(100.0)
            } else {
                0.0
            },
            prev: if stats.comparison.visits > 0.0 {
                (stats.comparison.bounces / stats.comparison.visits * 100.0).min(100.0)
            } else {
                0.0
            },
        };

        let time_spent = helpers::format_time_spent(stats.totaltime, stats.visits);

        Ok(ReportData {
            website_name: website.name.clone(),
            date: time_range.label,
            report_type: report_type.to_string(),
            stats,
            bounce_rate,
            time_spent,
            pages,
            countries,
            browsers,
            devices,
            referrers,
            events,
            events_unavailable,
        })
    }

    fn render_report(&self, data: &ReportData) -> Result<String> {
        debug!("Rendering report template");

        self.template.render("email", &data).map_err(|e| {
            error!("Failed to render template: {}", e);
            AppError::Template(format!("Failed to render report: {e}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::{Matcher, Server};
    use serde_json::json;

    #[tokio::test]
    async fn report_survives_a_failed_events_request() {
        let mut server = Server::new_async().await;
        let client = UmamiClient::new(server.url()).unwrap();
        let website: WebsiteConfig = toml::from_str(
            r#"
                id = "test-id"
                name = "Test Site"
                base_url = "https://analytics.example.com"
                recipients = ["admin@example.com"]
            "#,
        )
        .unwrap();

        let stats = json!({
            "pageviews": 100,
            "visitors": 50,
            "visits": 75,
            "bounces": 15,
            "totaltime": 3600,
            "comparison": {
                "pageviews": 90,
                "visitors": 45,
                "visits": 70,
                "bounces": 25,
                "totaltime": 3300
            }
        });
        let _stats = server
            .mock("GET", "/api/websites/test-id/stats")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(stats.to_string())
            .create_async()
            .await;

        let mut metric_mocks = Vec::new();
        for metric_type in ["path", "country", "browser", "device", "referrer"] {
            let mock = server
                .mock("GET", "/api/websites/test-id/metrics")
                .match_query(Matcher::UrlEncoded("type".into(), metric_type.into()))
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(r#"[{"x": "value", "y": 3}]"#)
                .create_async()
                .await;
            metric_mocks.push(mock);
        }

        let events = server
            .mock("GET", "/api/websites/test-id/metrics")
            .match_query(Matcher::UrlEncoded("type".into(), "event".into()))
            .with_status(500)
            .create_async()
            .await;

        let generator = ReportGenerator::new(Arc::new(Handlebars::new()));
        let time_range = generator.calculate_time_range(website.timezone, &ReportType::Daily);
        let data = generator
            .fetch_report_data(&client, &website, "token", time_range, &ReportType::Daily)
            .await
            .unwrap();

        events.assert_async().await;
        assert!(data.events_unavailable);
        assert!(data.events.is_empty());
        assert_eq!(data.stats.pageviews, 100.0);
        for metrics in [
            &data.pages,
            &data.countries,
            &data.browsers,
            &data.devices,
            &data.referrers,
        ] {
            assert_eq!(metrics.len(), 1);
        }
    }
}
