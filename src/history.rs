//! Local usage history and settings, stored as small JSON files.

use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::i18n::Language;

pub const RETENTION_MS: i64 = 14 * 24 * 60 * 60 * 1000;
pub const RANGE_24H_MS: i64 = 24 * 60 * 60 * 1000;
pub const RANGE_7D_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Sample {
    /// Unix time in milliseconds.
    pub t: i64,
    pub rolling: u8,
    pub weekly: u8,
    pub monthly: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct History {
    #[serde(default)]
    pub samples: Vec<Sample>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AlignX {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AlignY {
    Top,
    Center,
    #[default]
    Bottom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub poll_secs: u64,
    pub alerts_enabled: bool,
    /// Thresholds in percent used, for each rolling/weekly/monthly meter.
    pub warn_at: u8,
    pub critical_at: u8,
    pub chart_range_7d: bool,
    pub theme: ThemeMode,
    /// Panel background opacity in percent: 100, 90, 80 or 70.
    pub opacity: u8,
    pub align_x: AlignX,
    pub align_y: AlignY,
    /// Key of the chosen display (see `DisplayInfo::key`); `None` means the primary display.
    pub screen: Option<String>,
    /// Which quota windows the tray icon (and taskbar widget) may show.
    pub tray_rolling: bool,
    pub tray_weekly: bool,
    pub tray_monthly: bool,
    /// Inline readout overlay on the Windows taskbar.
    pub taskbar_widget: bool,
    /// Horizontal offset of the taskbar widget from the left edge of its display, in points.
    pub widget_offset_x: i32,
    /// Interface language: auto (system), French or English.
    pub language: Language,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            poll_secs: 300,
            alerts_enabled: true,
            warn_at: 80,
            critical_at: 95,
            chart_range_7d: false,
            theme: ThemeMode::System,
            opacity: 100,
            align_x: AlignX::End,
            align_y: AlignY::Bottom,
            screen: None,
            tray_rolling: true,
            tray_weekly: true,
            tray_monthly: true,
            taskbar_widget: true,
            widget_offset_x: 12,
            language: Language::Auto,
        }
    }
}

impl Settings {
    /// Flags in `[rolling, weekly, monthly]` order. At least one is always true.
    pub fn tray_flags(&self) -> [bool; 3] {
        let flags = [self.tray_rolling, self.tray_weekly, self.tray_monthly];
        if flags.iter().any(|&on| on) {
            flags
        } else {
            [true, true, true]
        }
    }
}

/// Tracks the highest alert level already shown for a meter, tied to its reset time.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AlertState {
    #[serde(default)]
    pub meters: std::collections::BTreeMap<String, AlertMark>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AlertMark {
    pub resets_at: String,
    pub level: u8,
}

pub fn data_dir() -> PathBuf {
    if cfg!(test) {
        // Unit tests save settings and history, so keep them off the user's real files.
        return std::env::temp_dir()
            .join("openkodo-quota-test")
            .join(std::process::id().to_string());
    }
    if cfg!(windows) {
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(base).join("openkodo-quota");
        }
    }
    if let Some(base) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(base).join("openkodo-quota");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".local").join("share").join("openkodo-quota")
}

fn ensure_dir() -> Option<PathBuf> {
    let dir = data_dir();
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

pub fn load_settings() -> Settings {
    let Some(dir) = ensure_dir() else {
        return Settings::default();
    };
    fs::read_to_string(dir.join("settings.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_settings(settings: &Settings) {
    let Some(dir) = ensure_dir() else { return };
    if let Ok(text) = serde_json::to_string_pretty(settings) {
        let _ = fs::write(dir.join("settings.json"), text);
    }
}

pub fn load_history() -> History {
    let Some(dir) = ensure_dir() else {
        return History::default();
    };
    fs::read_to_string(dir.join("history.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_history(history: &History) {
    let Some(dir) = ensure_dir() else { return };
    if let Ok(text) = serde_json::to_string(history) {
        let _ = fs::write(dir.join("history.json"), text);
    }
}

pub fn load_alert_state() -> AlertState {
    let Some(dir) = ensure_dir() else {
        return AlertState::default();
    };
    fs::read_to_string(dir.join("alerts.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_alert_state(state: &AlertState) {
    let Some(dir) = ensure_dir() else { return };
    if let Ok(text) = serde_json::to_string_pretty(state) {
        let _ = fs::write(dir.join("alerts.json"), text);
    }
}

impl History {
    pub fn push(&mut self, rolling: u8, weekly: u8, monthly: u8) {
        let now = Utc::now().timestamp_millis();
        // One sample every 30 seconds at most, so a short poll interval cannot flood the file.
        if let Some(last) = self.samples.last()
            && now - last.t < 30_000
        {
            return;
        }
        self.samples.push(Sample {
            t: now,
            rolling,
            weekly,
            monthly,
        });
        self.prune(now);
    }

    pub fn prune(&mut self, now_ms: i64) {
        let cutoff = now_ms - RETENTION_MS;
        let first_kept = self
            .samples
            .iter()
            .position(|s| s.t >= cutoff)
            .unwrap_or(self.samples.len());
        if first_kept > 0 {
            self.samples.drain(..first_kept);
        }
    }

    /// Samples within the last `window_ms`, oldest first.
    pub fn range(&self, window_ms: i64) -> impl Iterator<Item = &Sample> {
        let cutoff = Utc::now().timestamp_millis() - window_ms;
        self.samples.iter().filter(move |s| s.t >= cutoff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[test]
    fn push_rejects_bursts_and_prunes() {
        let mut h = History::default();
        h.push(10, 20, 30);
        h.push(11, 21, 31);
        assert_eq!(h.samples.len(), 1);
        let old = Utc::now().timestamp_millis() - RETENTION_MS - 1;
        h.samples.insert(
            0,
            Sample {
                t: old,
                rolling: 1,
                weekly: 1,
                monthly: 1,
            },
        );
        h.prune(Utc::now().timestamp_millis());
        assert_eq!(h.samples.len(), 1);
    }

    #[tear_pbt::test]
    fn prune_keeps_samples_from_the_cutoff_in_order() {
        let row = gens::tuple((
            gens::i64_range(-40..=40), // offset from the cutoff: covers the boundary at 0
            gens::u8_range(0..=120),
            gens::u8_range(0..=120),
            gens::u8_range(0..=120),
        ));
        let input_gen = gens::tuple((
            gens::i64_range(1_000_000_000..=1_000_100_000),
            gens::vec(row, 0..=12),
        ))
        .map(|(now_ms, rows)| {
            let cutoff = now_ms - RETENTION_MS;
            let mut samples: Vec<Sample> = rows
                .into_iter()
                .map(|(delta, rolling, weekly, monthly)| Sample {
                    t: cutoff + delta,
                    rolling,
                    weekly,
                    monthly,
                })
                .collect();
            // The app always stores samples sorted by time.
            samples.sort_by_key(|s| s.t);
            (now_ms, samples)
        });
        property(input_gen, |_cx, (now_ms, samples): (i64, Vec<Sample>)| {
            let cutoff = now_ms - RETENTION_MS;
            let expected: Vec<Sample> = samples.iter().copied().filter(|s| s.t >= cutoff).collect();
            let mut history = History { samples };
            history.prune(now_ms);
            prop_assert!(
                history.samples.iter().all(|s| s.t >= cutoff),
                "prune kept a sample older than the cutoff"
            );
            prop_assert_eq!(
                history.samples.as_slice(),
                expected.as_slice(),
                "prune keeps exactly the samples at or after the cutoff, in order"
            );
            let pruned = history.samples.clone();
            history.prune(now_ms);
            prop_assert_eq!(
                history.samples.as_slice(),
                pruned.as_slice(),
                "a second prune changes nothing"
            );
        })
        .check();
    }

    #[tear_pbt::test]
    fn tray_flags_keep_at_least_one_window() {
        property(
            gens::tuple((gens::bool(), gens::bool(), gens::bool())),
            |_cx, (rolling, weekly, monthly): (bool, bool, bool)| {
                let settings = Settings {
                    tray_rolling: rolling,
                    tray_weekly: weekly,
                    tray_monthly: monthly,
                    ..Settings::default()
                };
                let flags = settings.tray_flags();
                prop_assert!(
                    flags.iter().any(|&on| on),
                    "at least one tray window stays enabled"
                );
                if rolling || weekly || monthly {
                    prop_assert_eq!(
                        flags,
                        [rolling, weekly, monthly],
                        "an enabled selection is kept as is"
                    );
                } else {
                    prop_assert_eq!(
                        flags,
                        [true, true, true],
                        "no selection falls back to all three windows"
                    );
                }
            },
        )
        .check();
    }
}
