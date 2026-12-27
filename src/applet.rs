//! COSMIC panel applet mode: the shared anytaskbar widget hosted inside the COSMIC panel.
//!
//! The panel launches this process with `WAYLAND_SOCKET` and `COSMIC_PANEL_*` environment
//! variables. Our Rune window connects to the panel's embedded compositor and the panel places
//! it with the other applets.

use std::sync::Arc;
use std::time::Duration;

use crate::openkodo::{self, Usage};
use anytaskbar::{OnPress, WidgetState};
use rune::{App, AppSpec, Tx};

use crate::history;
use crate::i18n;
use crate::make_widget_state;

/// Whether this process was started as a COSMIC panel applet.
///
/// Checks the argument only: the panel's environment variables are inherited by child
/// processes, so `--open` spawned from the applet must not be mistaken for another applet.
pub fn is_applet() -> bool {
    std::env::args().any(|arg| arg == "--applet")
}

/// Horizontal alignment of the panel under the COSMIC applet wing that holds it.
fn panel_wing_align() -> Option<&'static str> {
    let applet = "dev.vasilvestre.OpenKodoQuotaApplet";
    let name = std::env::var("COSMIC_PANEL_NAME").ok()?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config"))
        })?;
    let dir = config.join(format!("cosmic/com.system76.CosmicPanel.{name}/v1"));
    if let Ok(center) = std::fs::read_to_string(dir.join("plugins_center"))
        && center.contains(applet)
    {
        return Some("center");
    }
    let wings = std::fs::read_to_string(dir.join("plugins_wings")).ok()?;
    let at = wings.find(applet)?;
    // The left wing list comes first, then the right wing list.
    let split = wings.find("],").unwrap_or(wings.len());
    Some(if at < split { "start" } else { "end" })
}

fn open_panel_pressed() -> OnPress {
    Arc::new(|| {
        if let Ok(exe) = std::env::current_exe() {
            let anchor = std::env::var("COSMIC_PANEL_ANCHOR").ok();
            let height = anytaskbar::cosmic_applet_height();
            let mut command = std::process::Command::new(exe);
            command.arg("--open");
            // The panel's compositor socket and settings belong to the applet, not the standalone app.
            for key in [
                "WAYLAND_SOCKET",
                "COSMIC_PANEL_NAME",
                "COSMIC_PANEL_OUTPUT",
                "COSMIC_PANEL_SPACING",
                "COSMIC_PANEL_ANCHOR",
                "COSMIC_PANEL_BACKGROUND",
                "COSMIC_PANEL_PADDING_OVERLAP",
                "COSMIC_PANEL_SIZE",
                "X_MINIMIZE_APPLET",
            ] {
                command.env_remove(key);
            }
            // The panel window sits against the COSMIC panel edge instead of the default corner.
            if let Some(anchor) = anchor {
                command.env(crate::PANEL_EDGE_ENV, anchor);
            }
            if let Some(height) = height {
                command.env(crate::PANEL_HEIGHT_ENV, height.to_string());
            }
            if let Some(align) = panel_wing_align() {
                command.env(crate::PANEL_ALIGN_ENV, align);
            }
            if let Ok(mut child) = command.spawn() {
                // Reap the child so clicks do not leave zombies under the panel.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        }
    })
}

/// Approximate content width in points for the widget row, used to size the panel cell.
fn content_width(state: &WidgetState) -> f32 {
    const CHAR_WIDTH: f32 = 8.5;
    let title: f32 = state
        .title
        .as_ref()
        .map_or(0.0, |title| title.chars().count() as f32 * CHAR_WIDTH + 10.0);
    let entries: f32 = state
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let gap = if index == 0 { 0.0 } else { 10.0 };
            gap + entry.badge.chars().count() as f32 * CHAR_WIDTH
                + 4.0
                + entry.value.chars().count() as f32 * CHAR_WIDTH
        })
        .sum();
    let placeholder: f32 = if state.entries.is_empty() {
        state
            .placeholder
            .as_ref()
            .map_or(48.0, |text| text.chars().count() as f32 * CHAR_WIDTH)
    } else {
        0.0
    };
    (8.0 + title + entries + placeholder).max(48.0).ceil()
}

fn build_state(
    settings: &history::Settings,
    lang: i18n::Lang,
    usage: Option<&Usage>,
    error: Option<&str>,
) -> WidgetState {
    make_widget_state(usage, error, settings, lang, Some(open_panel_pressed()))
}

fn fetch() -> (Option<Usage>, Option<String>) {
    let Some(found) = openkodo::find_key() else {
        crate::log_info("applet: no credential");
        return (None, Some("no credential".to_string()));
    };
    match openkodo::fetch(&found.key) {
        Ok(usage) => {
            crate::log_info("applet: quota fetched");
            (Some(usage), None)
        }
        Err(err) => {
            crate::log_error(&format!("applet: fetch failed: {err:?}"));
            (None, Some(format!("{err:?}")))
        }
    }
}

fn init() -> WidgetState {
    let settings = history::load_settings();
    let lang = i18n::resolve(settings.language);
    build_state(&settings, lang, None, None)
}

#[allow(unsafe_code)]
/// Runs the panel applet window: draws the shared anytaskbar widget with live quota data.
pub fn run() {
    // GPU warm-up opens its own Wayland connection when WAYLAND_DISPLAY is set, which consumes
    // WAYLAND_SOCKET and turns the panel applet into a floating window. The panel socket alone
    // is enough, so hide the session display name before Rune starts its threads.
    // SAFETY: the applet process is still single-threaded here.
    unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
    let settings = history::load_settings();
    let lang = i18n::resolve(settings.language);
    let height = anytaskbar::cosmic_applet_height().unwrap_or(32.0);
    let initial = build_state(&settings, lang, None, None);
    let width = content_width(&initial);
    let spec = AppSpec::new("OpenKodo", (width, height), init, anytaskbar::view);
    let app = App::new(spec).window_options(anytaskbar::cosmic_applet_window_options());
    let handle = app.handle();
    std::thread::Builder::new()
        .name("applet-poll".into())
        .spawn(move || {
            loop {
                let settings = history::load_settings();
                let lang = i18n::resolve(settings.language);
                let (usage, error) = fetch();
                let retry = error.is_some();
                let state = build_state(&settings, lang, usage.as_ref(), error.as_deref());
                let width = content_width(&state);
                handle.update(move |widget: &mut WidgetState, tx: &mut Tx| {
                    *widget = state;
                    tx.resize_window_instant((width, height));
                });
                // A failed fetch retries soon so the applet leaves its unavailable placeholder.
                let secs = if retry {
                    30
                } else {
                    settings.poll_secs.clamp(30, 3600)
                };
                std::thread::sleep(Duration::from_secs(secs));
            }
        })
        .ok();
    app.run();
}
