use std::error::Error as StdError;
use std::fmt;

pub type Result<T> = std::result::Result<T, AppError>;

#[derive(Debug)]
pub enum AppError {
    Io(std::io::Error),
    Config(String),
    /// A setting that stops the run before it starts.
    ConfigValidation(String),
    Api(String),
    Template(String),
    Smtp(String),
    /// Some recipients of one message could not be sent to. The text holds
    /// each one's own error, so it gets no prefix of its own.
    Delivery(String),
    Json(serde_json::Error),
    /// Where the config file is wrong and why, without any of its text: see
    /// [`AppError::toml`]. The `toml::de::Error` itself is not kept, because
    /// its `Display` quotes the faulty line and its `Debug` holds the whole
    /// file, passwords included.
    Toml(String),
    Request(reqwest::Error),
    Email(String),
    Handlebars(handlebars::RenderError),
    Url(url::ParseError),
    Task(String),
}

impl StdError for AppError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            // Self::TimeZone(e) => Some(e),  // chrono_tz::ParseError implements StdError
            Self::Json(e) => Some(e),
            Self::Request(e) => Some(e),
            Self::Handlebars(e) => Some(e),
            Self::Url(e) => Some(e),
            // String-based variants don't have a source
            Self::Config(_)
            | Self::ConfigValidation(_)
            | Self::Api(_)
            | Self::Template(_)
            | Self::Smtp(_)
            | Self::Delivery(_)
            | Self::Toml(_)
            | Self::Email(_)
            | Self::Task(_) => None,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "IO error: {e}"),
            Self::Config(msg) => write!(f, "Configuration error: {msg}"),
            Self::ConfigValidation(msg) => write!(f, "Config validation failed: {msg}"),
            Self::Api(msg) => write!(f, "API error: {msg}"),
            Self::Template(msg) => write!(f, "Template error: {msg}"),
            Self::Smtp(msg) => write!(f, "SMTP error: {msg}"),
            Self::Json(e) => write!(f, "JSON error: {e}"),
            Self::Toml(e) => write!(f, "TOML error: {e}"),
            Self::Request(e) => write!(f, "Request error: {e}"),
            Self::Email(msg) => write!(f, "Email error: {msg}"),
            Self::Handlebars(e) => write!(f, "Handlebars error: {e}"),
            Self::Url(e) => write!(f, "URL parsing error: {e}"),
            Self::Delivery(msg) | Self::Task(msg) => f.write_str(msg),
        }
    }
}

// Implement conversions from other error types
impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<reqwest::Error> for AppError {
    fn from(err: reqwest::Error) -> Self {
        Self::Request(err)
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

impl From<url::ParseError> for AppError {
    fn from(err: url::ParseError) -> Self {
        Self::Url(err)
    }
}

impl From<handlebars::RenderError> for AppError {
    fn from(err: handlebars::RenderError) -> Self {
        Self::Handlebars(err)
    }
}

impl From<handlebars::TemplateError> for AppError {
    fn from(err: handlebars::TemplateError) -> Self {
        Self::Template(err.to_string())
    }
}

impl From<lettre::error::Error> for AppError {
    fn from(err: lettre::error::Error) -> Self {
        Self::Smtp(err.to_string())
    }
}

impl From<lettre::transport::smtp::Error> for AppError {
    fn from(err: lettre::transport::smtp::Error) -> Self {
        Self::Smtp(err.to_string())
    }
}

impl From<lettre::address::AddressError> for AppError {
    fn from(err: lettre::address::AddressError) -> Self {
        Self::Email(err.to_string())
    }
}

impl From<&str> for AppError {
    fn from(msg: &str) -> Self {
        Self::Task(msg.to_string())
    }
}

impl From<String> for AppError {
    fn from(msg: String) -> Self {
        Self::Task(msg)
    }
}

// Helper methods for error classification
impl AppError {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_network_error(&self) -> bool {
        match self {
            Self::Request(e) => e.is_connect() || e.is_timeout(),
            Self::Api(msg) => msg.contains("network"),
            Self::Smtp(msg) => msg.contains("connection"),
            _ => false,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_auth_error(&self) -> bool {
        match self {
            Self::Api(msg) => msg.contains("unauthorized") || msg.contains("forbidden"),
            Self::Smtp(msg) => msg.contains("authentication"),
            _ => false,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_retryable(&self) -> bool {
        self.is_network_error()
            || match self {
                Self::Api(msg) => msg.contains("rate limit") || msg.contains("timeout"),
                Self::Smtp(msg) => msg.contains("try again"),
                _ => false,
            }
    }

    /// A config file that could not be parsed: what is wrong, and at which
    /// line and column of `content`. No text from a setting's value is
    /// included, because any line of the file may hold a password.
    ///
    /// There is deliberately no `From<toml::de::Error>`: its `Display` quotes
    /// the faulty line.
    pub fn toml(content: &str, error: &toml::de::Error) -> Self {
        let span = error.span();
        let source = span.clone().and_then(|span| content.get(span));
        let message = message_without_values(error.message(), source);
        Self::Toml(match span {
            Some(span) => {
                let (line, column) = line_and_column(content, span.start);
                format!("line {line}, column {column}: {message}")
            }
            None => message,
        })
    }

    // Helper constructors
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn config<T: ToString>(msg: T) -> Self {
        Self::Config(msg.to_string())
    }

    pub fn api<T: ToString>(msg: T) -> Self {
        Self::Api(msg.to_string())
    }

    pub fn task<T: ToString>(msg: T) -> Self {
        Self::Task(msg.to_string())
    }
}

/// The 1-based line and column (in characters) of byte `offset` in `content`.
fn line_and_column(content: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(content.len());
    while !content.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &content[..offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    (line, before[line_start..].chars().count() + 1)
}

/// The parser's `message` on one line, with the values it quotes removed.
/// `source` is the part of the file the error points at.
///
/// Syntax errors and missing, duplicate or unknown settings name only keys.
/// A wrong type, value or variant quotes the value, and so may the message of
/// a type that parses itself from a string (the timezone does).
fn message_without_values(message: &str, source: Option<&str>) -> String {
    /// What `serde` calls the kinds of value it finds.
    const KINDS: [&str; 8] = [
        "boolean",
        "integer",
        "floating point",
        "character",
        "string",
        "byte array",
        "sequence",
        "map",
    ];
    // The last one: the value before it may contain the same words.
    let expected = message
        .rsplit_once(", expected ")
        .map(|(_, expected)| format!(", expected {expected}"))
        .unwrap_or_default();

    for error in ["invalid type", "invalid value"] {
        if let Some(found) = message.strip_prefix(&format!("{error}: ")) {
            let kind = KINDS
                .into_iter()
                .find(|kind| found.starts_with(kind))
                .unwrap_or("value");
            return format!("{error}: {kind}{expected}");
        }
    }
    if message.starts_with("unknown variant ") {
        return format!("unknown variant{expected}");
    }

    let message = message.trim_end().replace('\n', "; ");
    match source.and_then(string_value) {
        Some(value) if !value.is_empty() => message.replace(&value, "<not shown>"),
        _ => message,
    }
}

/// The text of `source`, if it is a TOML string.
fn string_value(source: &str) -> Option<String> {
    if !source.starts_with(['"', '\'']) {
        return None;
    }
    let table: toml::Table = toml::from_str(&format!("value = {source}")).ok()?;
    table.get("value")?.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_conversions() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "file not found");
        let app_err: AppError = io_err.into();
        assert!(matches!(app_err, AppError::Io(_)));

        let str_err: AppError = "test error".into();
        assert!(matches!(str_err, AppError::Task(_)));

        let string_err: AppError = String::from("test error").into();
        assert!(matches!(string_err, AppError::Task(_)));
    }

    #[test]
    fn test_error_classification() {
        let network_err = AppError::Api("network timeout".to_string());
        assert!(network_err.is_network_error());
        assert!(!network_err.is_auth_error());

        let auth_err = AppError::Api("unauthorized access".to_string());
        assert!(!auth_err.is_network_error());
        assert!(auth_err.is_auth_error());

        let retry_err = AppError::Api("rate limit exceeded".to_string());
        assert!(retry_err.is_retryable());
    }

    #[test]
    fn test_error_display() {
        let err = AppError::config("invalid config");
        assert_eq!(err.to_string(), "Configuration error: invalid config");

        let err = AppError::api("API timeout");
        assert_eq!(err.to_string(), "API error: API timeout");

        let err = AppError::ConfigValidation("No websites configured".to_string());
        assert_eq!(
            err.to_string(),
            "Config validation failed: No websites configured"
        );

        let err = AppError::Delivery("Failed to send to 1 of 2 recipients".to_string());
        assert_eq!(err.to_string(), "Failed to send to 1 of 2 recipients");

        let err = AppError::task("Failed to process 1 websites");
        assert_eq!(err.to_string(), "Failed to process 1 websites");
    }

    #[test]
    fn offsets_become_lines_and_columns() {
        let content = "ab\ncdé = 1\n";
        assert_eq!(line_and_column(content, 0), (1, 1));
        assert_eq!(line_and_column(content, 2), (1, 3));
        assert_eq!(line_and_column(content, 3), (2, 1));
        // Columns count characters; `é` is two bytes.
        assert_eq!(line_and_column(content, 8), (2, 5));
        // Inside a character: its start.
        assert_eq!(line_and_column(content, 6), (2, 3));
        assert_eq!(line_and_column(content, content.len()), (3, 1));
        assert_eq!(line_and_column(content, 1000), (3, 1));
        assert_eq!(line_and_column("", 0), (1, 1));
    }

    const SECRET: &str = "SMTPSECRET";

    const CONFIG: &str = r#"[smtp]
host = "smtp.example.com"
port = 587
username = "test"
password = "SMTPSECRET"
from = "test@example.com"

[websites.test]
id = "test-id"
name = "Test Site"
base_url = "https://analytics.example.com"
username = "test"
password = "SMTPSECRET"
recipients = ["admin@example.com"]
timezone = "Europe/Paris"

[[websites.test.alerts]]
name = "Errors"
metric = "event"
event = "client-error"
condition = "above"
threshold = 10
window_minutes = 15
"#;

    /// The error shown for `CONFIG` with the first `from` replaced by `to`.
    fn error_for(from: &str, to: &str) -> String {
        assert!(CONFIG.contains(from), "{from}");
        let content = CONFIG.replacen(from, to, 1);
        let error = toml::from_str::<crate::config::Config>(&content).expect_err(to);
        let error = AppError::toml(&content, &error);
        let shown = error.to_string();
        assert!(!shown.contains(SECRET), "{shown}");
        assert!(!format!("{error:?}").contains(SECRET), "{error:?}");
        assert!(!shown.contains('\n'), "{shown}");
        shown
    }

    #[test]
    fn config_errors_say_where_without_quoting_the_file() {
        assert!(toml::from_str::<crate::config::Config>(CONFIG).is_ok());

        assert_eq!(
            error_for("Europe/Paris", "Mars/Olympus"),
            "TOML error: line 15, column 12: failed to parse timezone: '<not shown>'"
        );
        assert!(error_for("threshold = 10", "treshold = 10")
            .starts_with("TOML error: line 22, column 1: unknown field `treshold`"));
        assert_eq!(
            error_for(
                "condition = \"above\"\nthreshold = 10",
                "condition = \"below\"\nthreshold = 0"
            ),
            "TOML error: line 17, column 1: Alert \"Errors\": \
             \"below\" with threshold 0 can never fire"
        );
        assert!(error_for("host = \"smtp.example.com\"\n", "")
            .starts_with("TOML error: line 1, column 1: missing field `host`"));
    }

    #[test]
    fn config_errors_never_show_a_password() {
        let password = "password = \"SMTPSECRET\"";

        assert!(error_for(password, "password = \"SMTPSECRET")
            .starts_with("TOML error: line 5, column "));
        assert!(error_for(
            "[smtp]\nhost",
            "smtp = { password = \"SMTPSECRET\", port = }\n[other]\nhost"
        )
        .starts_with("TOML error: line 1, column "));
        assert!(error_for(password, "password = \"SMTPSECRET\" x")
            .starts_with("TOML error: line 5, column "));
        assert_eq!(
            error_for(password, "password = 12345"),
            "TOML error: line 5, column 12: invalid type: integer, expected a string"
        );
        assert!(!error_for(password, "password = 12345").contains("12345"));
        assert_eq!(
            error_for("port = 587", "port = \"SMTPSECRET, expected \""),
            "TOML error: line 3, column 8: invalid type: string, expected u16"
        );
        assert_eq!(
            error_for("port = 587", "port = 700000"),
            "TOML error: line 3, column 8: invalid value: integer, expected u16"
        );
        assert!(error_for("metric = \"event\"", "metric = \"SMTPSECRET\"")
            .starts_with("TOML error: line 19, column 10: unknown variant, expected one of"));
        assert!(error_for("Europe/Paris", SECRET).contains("timezone"));
    }
}
