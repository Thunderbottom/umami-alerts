use reqwest::{Client, StatusCode};
use serde::de::DeserializeOwned;
use std::time::Duration;
use tracing::{debug, instrument};

use super::models::{to_count, AuthResponse, Metric, Stats};
use crate::error::{AppError, Result};

const API_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct UmamiClient {
    client: Client,
    base_url: String,
}

impl UmamiClient {
    pub fn new(base_url: String) -> Result<Self> {
        let client = Client::builder()
            .timeout(API_TIMEOUT)
            .build()
            .map_err(|e| AppError::api(format!("Failed to create HTTP client: {e}")))?;

        // Ensure base_url doesn't end with a slash
        let base_url = base_url.trim_end_matches('/').to_string();

        Ok(Self { client, base_url })
    }

    /// The website's dashboard page in Umami.
    pub fn website_url(&self, website_id: &str) -> String {
        format!("{}/websites/{website_id}", self.base_url)
    }

    #[instrument(skip(self, password))]
    pub async fn authenticate(&self, username: &str, password: &str) -> Result<String> {
        debug!("Authenticating with Umami API");

        let response = self
            .client
            .post(format!("{}/api/auth/login", self.base_url))
            .json(&serde_json::json!({
                "username": username,
                "password": password,
            }))
            .send()
            .await
            .map_err(|e| AppError::api(format!("Authentication request failed: {e}")))?;

        match response.status() {
            StatusCode::OK => {
                let auth = response.json::<AuthResponse>().await.map_err(|e| {
                    AppError::api(format!("Failed to parse authentication response: {e}"))
                })?;
                Ok(auth.token)
            }
            status => {
                let error = response
                    .text()
                    .await
                    .unwrap_or_else(|_| "Unknown error".to_string());
                debug!("Authentication failed with status {status}: {error}");
                Err(AppError::api(format!(
                    "Authentication failed ({status}): {error}"
                )))
            }
        }
    }

    #[instrument(skip(self, token))]
    pub async fn get_stats(
        &self,
        token: &str,
        website_id: &str,
        start_at: i64,
        end_at: i64,
    ) -> Result<Stats> {
        debug!("Fetching stats for website {}", website_id);

        self.get_json(
            token,
            &format!("/api/websites/{website_id}/stats"),
            &[
                ("startAt", start_at.to_string()),
                ("endAt", end_at.to_string()),
            ],
            "stats",
        )
        .await
    }

    #[instrument(skip(self, token))]
    pub async fn get_metrics(
        &self,
        token: &str,
        website_id: &str,
        metric_type: &str,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<Metric>> {
        debug!(
            "Fetching {} metrics for website {} (limit: {})",
            metric_type, website_id, limit
        );

        let mut metrics: Vec<Metric> = self
            .get_json(
                token,
                &format!("/api/websites/{website_id}/metrics"),
                &[
                    ("type", metric_type.to_string()),
                    ("startAt", start_at.to_string()),
                    ("endAt", end_at.to_string()),
                    ("limit", limit.to_string()),
                ],
                "metrics",
            )
            .await?;

        if metric_type == "country" {
            for metric in &mut metrics {
                debug!("Processing country code: '{}'", metric.x);
                metric.x = crate::config::get_country_name(&metric.x);
            }
        }

        Ok(metrics)
    }

    /// How many times the custom event `event_name` happened between
    /// `start_at` and `end_at` (milliseconds, both inclusive).
    #[instrument(skip(self, token))]
    pub async fn get_event_count(
        &self,
        token: &str,
        website_id: &str,
        event_name: &str,
        start_at: i64,
        end_at: i64,
    ) -> Result<u64> {
        debug!("Counting event {} for website {}", event_name, website_id);

        let metrics: Vec<Metric> = self
            .get_json(
                token,
                &format!("/api/websites/{website_id}/metrics"),
                &[
                    ("type", "event".to_string()),
                    ("startAt", start_at.to_string()),
                    ("endAt", end_at.to_string()),
                    // Always spell the operator out: a bare name that happens
                    // to start with one (such as "c.") would be read as that
                    // operator.
                    ("event", format!("eq.{event_name}")),
                ],
                "event count",
            )
            .await?;

        Ok(metrics
            .iter()
            .filter(|metric| metric.x == event_name)
            .map(|metric| to_count(metric.y))
            .sum())
    }

    /// An authenticated GET of `path` (which starts with `/`) on the Umami
    /// server, parsed from JSON. `what` names the data in error messages.
    async fn get_json<T: DeserializeOwned>(
        &self,
        token: &str,
        path: &str,
        query: &[(&str, String)],
        what: &str,
    ) -> Result<T> {
        let response = self
            .client
            .get(format!("{}{path}", self.base_url))
            .query(query)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::api(format!("Failed to fetch {what}: {e}")))?;

        self.handle_response(response).await
    }

    /// Failures are returned, not logged as errors: the caller knows whether
    /// one is an error or something it can do without.
    async fn handle_response<T>(&self, response: reqwest::Response) -> Result<T>
    where
        T: DeserializeOwned,
    {
        match response.status() {
            StatusCode::OK => response
                .json::<T>()
                .await
                .map_err(|e| AppError::api(format!("Failed to parse API response: {e}"))),
            StatusCode::UNAUTHORIZED => {
                debug!("API authentication failed");
                Err(AppError::api("Authentication token expired or invalid"))
            }
            StatusCode::NOT_FOUND => {
                debug!("API endpoint or resource not found");
                Err(AppError::api("Resource not found"))
            }
            StatusCode::TOO_MANY_REQUESTS => {
                debug!("API rate limit exceeded");
                Err(AppError::api("Rate limit exceeded"))
            }
            status => {
                let error = response
                    .text()
                    .await
                    .unwrap_or_else(|_| "Unknown error".to_string());
                debug!("API request failed with status {}: {}", status, error);
                Err(AppError::api(format!(
                    "API request failed ({status}): {error}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Server;
    use serde_json::json;

    #[tokio::test]
    async fn test_authentication_success() {
        let mut server = Server::new_async().await;
        let client = UmamiClient::new(server.url()).unwrap();

        let _mock = server
            .mock("POST", "/api/auth/login")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"token": "test-token"}"#)
            .create_async()
            .await;

        let result = client.authenticate("test", "password").await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "test-token");
    }

    #[tokio::test]
    async fn test_authentication_failure() {
        let mut server = Server::new_async().await;
        let client = UmamiClient::new(server.url()).unwrap();

        let _mock = server
            .mock("POST", "/api/auth/login")
            .with_status(401)
            .with_header("content-type", "application/json")
            .with_body(r#"{"error": "Invalid credentials"}"#)
            .create_async()
            .await;

        let result = client.authenticate("test", "wrong").await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::Api(_)));
    }

    #[tokio::test]
    async fn test_get_stats_success() {
        let mut server = Server::new_async().await;
        let client = UmamiClient::new(server.url()).unwrap();

        let stats = json!({
            "pageviews": 100,
            "visitors": 50,
            "visits": 75,
            "bounces": 20,
            "totaltime": 3600,
            "comparison": {
                "pageviews": 90,
                "visitors": 45,
                "visits": 70,
                "bounces": 25,
                "totaltime": 3300
            }
        });

        let _mock = server
            .mock("GET", "/api/websites/test-id/stats")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(stats.to_string())
            .create_async()
            .await;

        let result = client.get_stats("token", "test-id", 0, 1000).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_get_event_count_sends_exact_event_filter() {
        let mut server = Server::new_async().await;
        let client = UmamiClient::new(server.url()).unwrap();

        let mock = server
            .mock("GET", "/api/websites/test-id/metrics")
            .match_header("authorization", "Bearer umami_key")
            .match_query(mockito::Matcher::AllOf(vec![
                mockito::Matcher::UrlEncoded("type".into(), "event".into()),
                mockito::Matcher::UrlEncoded("startAt".into(), "1000".into()),
                mockito::Matcher::UrlEncoded("endAt".into(), "2000".into()),
                mockito::Matcher::UrlEncoded("event".into(), "eq.c.signup".into()),
            ]))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"[{"x": "c.signup", "y": 7}]"#)
            .create_async()
            .await;

        let count = client
            .get_event_count("umami_key", "test-id", "c.signup", 1000, 2000)
            .await
            .unwrap();
        assert_eq!(count, 7);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_get_event_count_counts_only_the_named_event() {
        let mut server = Server::new_async().await;
        let client = UmamiClient::new(server.url()).unwrap();

        let _mock = server
            .mock("GET", "/api/websites/test-id/metrics")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"[{"x": "other", "y": 50}]"#)
            .create_async()
            .await;

        let count = client
            .get_event_count("token", "test-id", "signup", 0, 1)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn test_get_event_count_reports_auth_failure() {
        let mut server = Server::new_async().await;
        let client = UmamiClient::new(server.url()).unwrap();

        let _mock = server
            .mock("GET", "/api/websites/test-id/metrics")
            .match_query(mockito::Matcher::Any)
            .with_status(401)
            .create_async()
            .await;

        let result = client
            .get_event_count("bad", "test-id", "signup", 0, 1)
            .await;
        assert!(matches!(result, Err(AppError::Api(_))));
    }
}
