//! What `--mode alerts` remembers between runs, per website and then per
//! alert recipient: which alerts are firing, when each was last emailed, and
//! how far each `new` rule has counted.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};

const STATE_VERSION: u32 = 2;

/// One rule's memory.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleState {
    /// What the rule checked when this state was written (see
    /// `AlertRule::fingerprint`). If the rule is edited to check something
    /// else, its old state is dropped instead of being applied to it.
    #[serde(default)]
    pub fingerprint: String,
    /// Set while a threshold rule is firing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firing_since: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_notified_at: Option<DateTime<Utc>>,
    /// `new` rules only: the end of the last range counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<DateTime<Utc>>,
}

/// Rule states by rule name. Sorted, so the file is stable between runs.
pub type RuleStates = BTreeMap<String, RuleState>;

/// One website's memory: each alert recipient's own rule states, by address
/// as written in the config. A recipient whose email failed stays behind the
/// others until it is delivered.
pub type WebsiteState = BTreeMap<String, RuleStates>;

/// The whole state file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertState {
    pub version: u32,
    /// By the website's key in the config file (`[websites.<key>]`), then
    /// by alert recipient, then by rule name.
    #[serde(default)]
    pub websites: BTreeMap<String, WebsiteState>,
}

/// The part of the state file that every version has.
#[derive(Deserialize)]
struct Header {
    version: u32,
}

impl Default for AlertState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            websites: BTreeMap::new(),
        }
    }
}

impl AlertState {
    /// Reads the state file. A missing file is a first run. A file that
    /// cannot be read is an error, not a fresh start: starting over would
    /// re-send every firing alert.
    pub fn load(path: &Path) -> Result<Self> {
        let content = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(AppError::Config(format!(
                    "Cannot read alert state file {}: {e}",
                    path.display()
                )))
            }
        };

        let invalid = |e: serde_json::Error| {
            AppError::Config(format!(
                "Alert state file {} is not valid ({e}). Fix or delete it; \
                 deleting it re-sends any alert that is still firing.",
                path.display()
            ))
        };

        // The version first: another version's file has another shape, and
        // would otherwise be reported as invalid.
        let Header { version } = serde_json::from_str(&content).map_err(invalid)?;
        if version != STATE_VERSION {
            return Err(AppError::Config(format!(
                "Alert state file {} has version {version}, this build reads version {STATE_VERSION}",
                path.display()
            )));
        }

        serde_json::from_str(&content).map_err(invalid)
    }

    /// Writes the state file atomically: a crash mid-write leaves the
    /// previous file in place, never a truncated one.
    pub fn save(&self, path: &Path) -> Result<()> {
        let temporary = sibling(path, "tmp");
        let json = serde_json::to_string_pretty(self)?;

        {
            let mut file = File::create(&temporary)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }
        fs::rename(&temporary, path)?;
        Ok(())
    }
}

/// An exclusive lock beside the state file, held for the whole alerts run,
/// so two runs (a slow one and the next cron tick) never both email.
/// The operating system releases it when the process exits, even on a crash.
pub struct StateLock {
    _file: File,
}

impl StateLock {
    /// `Ok(None)`: another run holds the lock.
    pub fn try_acquire(state_path: &Path) -> Result<Option<Self>> {
        let path = sibling(state_path, "lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| {
                AppError::Config(format!("Cannot open lock file {}: {e}", path.display()))
            })?;

        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(AppError::Config(format!(
                "Cannot lock {}: {e}",
                path.display()
            ))),
        }
    }
}

/// `state.json` → `state.json.<extension>`.
fn sibling(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("umami-alerts-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_file_is_a_first_run() {
        let dir = temp_dir("missing");
        let state = AlertState::load(&dir.join("state.json")).unwrap();
        assert_eq!(state, AlertState::default());
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("state.json");
        let mut state = AlertState::default();
        state
            .websites
            .entry("site".into())
            .or_default()
            .entry("a@example.com".into())
            .or_default()
            .insert(
                "errors".into(),
                RuleState {
                    fingerprint: "f".into(),
                    firing_since: Some(Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap()),
                    last_notified_at: None,
                    last_checked_at: None,
                },
            );

        state.save(&path).unwrap();
        assert_eq!(AlertState::load(&path).unwrap(), state);
        assert!(!sibling(&path, "tmp").exists());
    }

    #[test]
    fn corrupt_file_is_an_error_not_a_reset() {
        let dir = temp_dir("corrupt");
        let path = dir.join("state.json");
        fs::write(&path, "{ not json").unwrap();
        assert!(matches!(AlertState::load(&path), Err(AppError::Config(_))));
    }

    #[test]
    fn unknown_version_is_an_error() {
        let dir = temp_dir("version");
        let path = dir.join("state.json");
        // A version 1 file, whose rule states were not kept per recipient,
        // and a newer file.
        let version_1 = r#"{
            "version": 1,
            "websites": {
                "site": {
                    "Child added": {
                        "fingerprint": "event|child-added|New||",
                        "last_checked_at": "2026-12-26T01:06:48.720463Z"
                    },
                    "Error spike": { "fingerprint": "event|client-error|Above|2|5" }
                }
            }
        }"#;
        for (version, json) in [(1, version_1), (99, r#"{"version": 99, "websites": []}"#)] {
            fs::write(&path, json).unwrap();
            let error = AlertState::load(&path).unwrap_err();
            assert!(matches!(error, AppError::Config(_)));
            assert!(
                error
                    .to_string()
                    .contains(&format!("has version {version},")),
                "{error}"
            );
        }
    }

    #[test]
    fn lock_is_exclusive_until_dropped() {
        let dir = temp_dir("lock");
        let path = dir.join("state.json");

        let first = StateLock::try_acquire(&path).unwrap();
        assert!(first.is_some());
        assert!(StateLock::try_acquire(&path).unwrap().is_none());

        drop(first);
        assert!(StateLock::try_acquire(&path).unwrap().is_some());
    }
}
