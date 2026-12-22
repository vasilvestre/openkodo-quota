//! OpenKodo subscription usage API client and local credential lookup.
//!
//! The usage endpoint is documented for quota plugins:
//! `GET https://api.openkodo.ai/api/plugin/usage` with the account API key.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::Value;

pub const USAGE_URL: &str = "https://api.openkodo.ai/api/plugin/usage";
const USER_AGENT: &str = "openkodo-quota/0.1";
const INTEGRATION: &str = "openkodo";

/// The three OpenKodo quota windows. `monthly` is the plan allowance and
/// resets at `period_end`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Usage {
    pub rolling: Meter,
    pub weekly: Meter,
    pub monthly: Meter,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Meter {
    pub status: String,
    pub percent: u8,
    pub resets_at: String,
}

impl Meter {
    /// Used share is capped to 0..=100 for display.
    pub fn used(&self) -> u8 {
        self.percent.min(100)
    }

    pub fn remaining(&self) -> u8 {
        100u8.saturating_sub(self.used())
    }

    pub fn rate_limited(&self) -> bool {
        self.status == "rate-limited"
    }

    pub fn resets_at(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.resets_at)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    }

    /// Seconds until the meter resets. Negative when the reset time has passed.
    pub fn reset_in_secs(&self) -> Option<i64> {
        self.resets_at().map(|at| (at - Utc::now()).num_seconds())
    }
}

/// Why a usage request failed. Callers format the text in their own language.
#[derive(Debug, Clone, PartialEq)]
pub enum FetchError {
    /// The request failed.
    Network(String),
    /// Reading the response body failed.
    Body(String),
    /// HTTP 401.
    Refused,
    /// HTTP 403.
    NoSubscription,
    /// Any other HTTP status.
    UnexpectedStatus(u16),
    BadJson(String),
}

/// The OpenKodo key found on this machine and the place it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundKey {
    pub key: String,
    pub source: String,
}

#[derive(Debug, Deserialize)]
struct OpenKodoUsage {
    #[serde(default)]
    plan_used_pct: Option<f64>,
    #[serde(default)]
    window_5h_used_pct: Option<f64>,
    #[serde(default)]
    window_7d_used_pct: Option<f64>,
    #[serde(default)]
    resets_5h_at: Option<String>,
    #[serde(default)]
    resets_7d_at: Option<String>,
    #[serde(default)]
    period_end: Option<String>,
}

fn meter(percent: Option<f64>, resets_at: Option<String>) -> Meter {
    let value = percent.unwrap_or(0.0);
    let finite = if value.is_finite() { value } else { 0.0 };
    Meter {
        status: if finite >= 100.0 {
            "rate-limited".into()
        } else {
            "ok".into()
        },
        // Floor so a nearly full window does not read 100 % before it is limited.
        percent: finite.clamp(0.0, 100.0).floor() as u8,
        resets_at: resets_at.unwrap_or_default(),
    }
}

pub fn parse_usage(body: &str) -> Result<Usage, FetchError> {
    let parsed: OpenKodoUsage =
        serde_json::from_str(body).map_err(|err| FetchError::BadJson(err.to_string()))?;
    Ok(Usage {
        rolling: meter(parsed.window_5h_used_pct, parsed.resets_5h_at),
        weekly: meter(parsed.window_7d_used_pct, parsed.resets_7d_at),
        monthly: meter(parsed.plan_used_pct, parsed.period_end),
    })
}

/// Fetch the current OpenKodo quota meters with the account API key.
pub fn fetch(key: &str) -> Result<Usage, FetchError> {
    fetch_from(USAGE_URL, key)
}

fn fetch_from(url: &str, key: &str) -> Result<Usage, FetchError> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        // Without this, ureq 3 turns 4xx and 5xx into a transport error.
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut response = agent
        .get(url)
        .header("Authorization", format!("Bearer {key}"))
        .header("Accept", "application/json")
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|err| FetchError::Network(err.to_string()))?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| FetchError::Body(err.to_string()))?;
    if status != 200 {
        return Err(match status {
            401 => FetchError::Refused,
            403 => FetchError::NoSubscription,
            code => FetchError::UnexpectedStatus(code),
        });
    }
    parse_usage(&body)
}

/// Returns the OpenKodo key from `OPENKODO_API_KEY`, the OpenKodo CLI config,
/// then from OpenCode's `opencode.db` or `auth.json` (`integration_id = "openkodo"`).
pub fn find_key() -> Option<FoundKey> {
    if let Ok(raw) = std::env::var("OPENKODO_API_KEY") {
        let key = raw.trim();
        if !key.is_empty() {
            return Some(FoundKey {
                key: key.to_string(),
                source: "OPENKODO_API_KEY".into(),
            });
        }
    }
    for path in cli_config_paths() {
        if let Some(key) = key_from_cli_config(&path) {
            return Some(FoundKey {
                key,
                source: path.display().to_string(),
            });
        }
    }
    for dir in ordered_data_dirs() {
        if let Some(db) = &dir.database
            && let Some(key) = key_from_db(db)
        {
            return Some(FoundKey {
                key,
                source: db.display().to_string(),
            });
        }
        if let Some(auth) = &dir.auth_json
            && let Some(key) = key_from_auth_json(auth)
        {
            return Some(FoundKey {
                key,
                source: auth.display().to_string(),
            });
        }
    }
    None
}

fn existing(path: PathBuf) -> Option<PathBuf> {
    path.is_file().then_some(path)
}

/// `ok` CLI settings, written by `ok auth login`.
fn cli_config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut add = |path: PathBuf| {
        if !paths.contains(&path) {
            paths.push(path);
        }
    };
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        add(PathBuf::from(xdg).join("openkodo").join("config.json"));
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Some(home) = std::env::var_os(var) {
            add(PathBuf::from(home)
                .join(".config")
                .join("openkodo")
                .join("config.json"));
        }
    }
    paths
}

fn key_from_cli_config(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    let key = json.get("api_key").and_then(Value::as_str)?.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

struct DataFiles {
    database: Option<PathBuf>,
    auth_json: Option<PathBuf>,
    modified: Option<SystemTime>,
}

fn ordered_data_dirs() -> Vec<DataFiles> {
    let mut dirs: Vec<DataFiles> = data_dirs()
        .into_iter()
        .map(|dir| {
            let database = existing(dir.join("opencode.db"));
            let auth_json = existing(dir.join("auth.json"));
            let modified = [&database, &auth_json]
                .into_iter()
                .flatten()
                .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
                .max();
            DataFiles {
                database,
                auth_json,
                modified,
            }
        })
        .filter(|dir| dir.database.is_some() || dir.auth_json.is_some())
        .collect();
    // Newest file wins, so a recent login in either environment is picked up.
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.modified));
    dirs
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        dirs.push(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("opencode"),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("opencode");
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        let path = PathBuf::from(xdg).join("opencode");
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    // WSL distributions exposed to Windows as a UNC share.
    if let Ok(entries) = fs::read_dir(r"\\wsl.localhost") {
        for distro in entries.flatten() {
            let root = distro.path();
            if let Ok(homes) = fs::read_dir(root.join("home")) {
                for home in homes.flatten() {
                    dirs.push(home.path().join(".local").join("share").join("opencode"));
                }
            }
            dirs.push(
                root.join("root")
                    .join(".local")
                    .join("share")
                    .join("opencode"),
            );
        }
    }
    dirs
}

fn credential_key(value: &str) -> Option<String> {
    let json: Value = serde_json::from_str(value).ok()?;
    let key = json
        .get("key")
        .and_then(Value::as_str)
        .or_else(|| json.get("access").and_then(Value::as_str))?
        .trim();
    (!key.is_empty()).then(|| key.to_owned())
}

fn key_from_db(path: &Path) -> Option<String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT value FROM credential WHERE integration_id = ?1 \
             ORDER BY active DESC, time_updated DESC",
        )
        .ok()?;
    let rows = stmt
        .query_map([INTEGRATION], |row| row.get::<_, String>(0))
        .ok()?;
    rows.flatten().find_map(|value| credential_key(&value))
}

fn key_from_auth_json(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    credential_key(&json.get(INTEGRATION)?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const OK_BODY: &str = r#"{
        "api_version": 1,
        "plan": "Pro",
        "plan_used_pct": 19.3,
        "window_5h_used_pct": 94.4,
        "window_7d_used_pct": 38.6,
        "resets_5h_at": "2026-11-30T16:11:44Z",
        "resets_7d_at": "2026-12-07T10:02:22Z",
        "period_end": "2026-12-30T10:02:22Z"
    }"#;

    fn serve_once(status: u16, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
        });
        format!("http://{addr}/api/plugin/usage")
    }

    #[test]
    fn parses_the_documented_usage_response() {
        let url = serve_once(200, OK_BODY);
        let usage = fetch_from(&url, "ok_live_test").unwrap();
        assert_eq!(usage.rolling.used(), 94);
        assert_eq!(usage.weekly.used(), 38);
        assert_eq!(usage.monthly.used(), 19);
        assert!(usage.rolling.resets_at().is_some());
        assert!(usage.weekly.resets_at().is_some());
        assert_eq!(
            usage.monthly.resets_at().unwrap().to_rfc3339(),
            "2026-12-30T10:02:22+00:00"
        );
        assert!(!usage.rolling.rate_limited());
    }

    #[test]
    fn maps_http_statuses_to_error_variants() {
        assert_eq!(
            fetch_from(&serve_once(401, "{}"), "key"),
            Err(FetchError::Refused)
        );
        assert_eq!(
            fetch_from(&serve_once(403, "{}"), "key"),
            Err(FetchError::NoSubscription)
        );
        assert_eq!(
            fetch_from(&serve_once(501, "{}"), "key"),
            Err(FetchError::UnexpectedStatus(501))
        );
        assert!(matches!(
            fetch_from(&serve_once(200, "not json"), "key"),
            Err(FetchError::BadJson(_))
        ));
    }

    #[test]
    fn percent_floors_and_marks_only_a_full_window_limited() {
        let usage = parse_usage(
            r#"{"plan_used_pct": 100, "window_5h_used_pct": 99.9, "window_7d_used_pct": -3}"#,
        )
        .unwrap();
        assert_eq!(usage.monthly.used(), 100);
        assert!(usage.monthly.rate_limited());
        assert_eq!(usage.rolling.used(), 99);
        assert!(!usage.rolling.rate_limited());
        assert_eq!(usage.weekly.used(), 0);
        assert!(!usage.weekly.rate_limited());
    }

    #[test]
    fn reads_key_from_cli_config() {
        let path =
            std::env::temp_dir().join(format!("openkodo-quota-config-{}.json", std::process::id()));
        fs::write(
            &path,
            r#"{"api_key":"ok_live_cli","base_url":"https://api.openkodo.ai","plan":"Go"}"#,
        )
        .unwrap();
        assert_eq!(key_from_cli_config(&path).as_deref(), Some("ok_live_cli"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reads_key_from_openkodo_credential_values() {
        assert_eq!(
            credential_key(r#"{"type":"key","key":"ok_live_abc"}"#).as_deref(),
            Some("ok_live_abc")
        );
        assert_eq!(
            credential_key(r#"{"access":"ok_live_def"}"#).as_deref(),
            Some("ok_live_def")
        );
        assert_eq!(credential_key(r#"{"type":"api","key":"  "}"#), None);
    }

    #[test]
    fn reads_openkodo_credentials_from_database_and_auth_json() {
        let db_path =
            std::env::temp_dir().join(format!("openkodo-quota-{}.db", std::process::id()));
        let _ = fs::remove_file(&db_path);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE credential (
                    id TEXT PRIMARY KEY,
                    integration_id TEXT,
                    value TEXT NOT NULL,
                    active INTEGER,
                    time_updated INTEGER NOT NULL
                )",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO credential (id, integration_id, value, active, time_updated) \
                 VALUES ('c1', 'openkodo', ?1, 1, 0)",
                [r#"{"type":"key","key":"ok_live_db"}"#],
            )
            .unwrap();
        }
        assert_eq!(key_from_db(&db_path).as_deref(), Some("ok_live_db"));
        let _ = fs::remove_file(&db_path);

        let auth_path =
            std::env::temp_dir().join(format!("openkodo-quota-{}.json", std::process::id()));
        fs::write(
            &auth_path,
            r#"{"openkodo":{"type":"api","key":"ok_live_json"},"other":{"key":"x"}}"#,
        )
        .unwrap();
        assert_eq!(
            key_from_auth_json(&auth_path).as_deref(),
            Some("ok_live_json")
        );
        let _ = fs::remove_file(&auth_path);
    }
}
