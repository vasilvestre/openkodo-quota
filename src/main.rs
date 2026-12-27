#![deny(unsafe_code)]
// Release builds are GUI apps: no console window when launched from Explorer or at login.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! OpenKodo quota tray app, built with the Rune UI framework.

#[cfg(target_os = "linux")]
mod applet;
mod history;
mod i18n;
mod icon;
mod openkodo;
mod view;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::openkodo::{FetchError, Meter, Usage};
use chrono::{DateTime, Local, Utc};
use history::{AlertMark, AlertState, AlignX, AlignY, History, Sample, Settings, ThemeMode};
use i18n::{Lang, t, window_badge};
use icon::{Severity, Window};
use rune::{
    App, AppHandle, AppSpec, DisplayTarget, KeyPolicy, NativeDisplayId, OverlayHandle,
    OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, Tray, TrayEvent, TrayItem,
    TraySpec, Tx,
};
#[cfg(not(target_os = "linux"))]
use rune::WindowOptions;
use rune_notify::{Identity, Notification};

const APP_ID: &str = "dev.vasilvestre.openkodo-quota";
const PANEL_SIZE: (f32, f32) = (360.0, 652.0);
/// Set by the COSMIC applet so its panel window attaches to the panel edge.
const PANEL_EDGE_ENV: &str = "QUOTA_PANEL_EDGE";
/// Height in points of the COSMIC panel band the applet sits in.
const PANEL_HEIGHT_ENV: &str = "QUOTA_PANEL_HEIGHT";
/// Horizontal alignment of the COSMIC panel wing that holds the applet.
const PANEL_ALIGN_ENV: &str = "QUOTA_PANEL_ALIGN";

/// Timestamp (unix ms) of the last focus loss, used to tell a tray click apart from a toggle.
static LAST_BLUR_MS: AtomicU64 = AtomicU64::new(0);
/// Set by `--open` so the first panel open waits for the displays to be known.
static PENDING_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One connected display, reduced to what the panel position and settings need.
#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub key: String,
    pub label: String,
    /// Number in the system display name ("\\.\DISPLAY2" -> "2"), when it has one.
    pub number: Option<String>,
    pub primary: bool,
    pub pos_x: f64,
    pub pos_y: f64,
    pub size_w: f64,
    pub size_h: f64,
    pub work_x: f64,
    pub work_y: f64,
    pub work_w: f64,
    pub work_h: f64,
    pub scale: f64,
    pub native: Option<NativeDisplayId>,
}

impl DisplayInfo {
    fn from_rune(d: &rune::Display, index: usize) -> DisplayInfo {
        let ((wx, wy), (ww, wh)) = d.work_area();
        let name = d.name.clone().unwrap_or_default();
        let key = if name.is_empty() {
            if d.primary {
                "primary".to_string()
            } else {
                format!("pos:{},{}", d.position.0, d.position.1)
            }
        } else {
            name.clone()
        };
        let digits: String = name
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        let label = if d.primary {
            "Principal".to_string()
        } else if !digits.is_empty() {
            format!("Écran {digits}")
        } else {
            format!("Écran {}", index + 1)
        };
        let number = if digits.is_empty() {
            None
        } else {
            Some(digits)
        };
        DisplayInfo {
            key,
            label,
            number,
            primary: d.primary,
            pos_x: d.position.0 as f64,
            pos_y: d.position.1 as f64,
            size_w: d.size.0 as f64,
            size_h: d.size.1 as f64,
            work_x: wx as f64,
            work_y: wy as f64,
            work_w: ww as f64,
            work_h: wh as f64,
            scale: d.scale.max(0.5),
            native: d.native_id(),
        }
    }
}

/// Handle to the panel window or overlay, so state changes can move and open it everywhere.
#[derive(Clone)]
pub enum PanelHandle {
    Window(AppHandle<State>),
    Overlay {
        slot: Arc<Mutex<Option<OverlayHandle<State>>>>,
        visible: Arc<AtomicBool>,
    },
}

impl PanelHandle {
    pub fn update(&self, f: impl FnOnce(&mut State, &mut Tx) + Send + 'static) {
        match self {
            PanelHandle::Window(handle) => handle.update(f),
            PanelHandle::Overlay { slot, .. } => {
                if let Some(handle) = slot.lock().ok().and_then(|guard| guard.clone()) {
                    handle.update(f);
                }
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        match self {
            PanelHandle::Window(handle) => handle.is_visible(),
            PanelHandle::Overlay { visible, .. } => visible.load(Ordering::Relaxed),
        }
    }

    pub fn set_visible(&self, shown: bool) {
        if let PanelHandle::Overlay { visible, .. } = self {
            visible.store(shown, Ordering::Relaxed);
        }
    }

    pub fn open(&self) {
        match self {
            PanelHandle::Window(handle) => handle.open(),
            PanelHandle::Overlay { slot, visible } => {
                if let Some(handle) = slot.lock().ok().and_then(|guard| guard.clone()) {
                    handle.show();
                    handle.request_keys();
                    visible.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    pub fn hide(&self) {
        match self {
            PanelHandle::Window(handle) => handle.hide(),
            PanelHandle::Overlay { slot, visible } => {
                if let Some(handle) = slot.lock().ok().and_then(|guard| guard.clone()) {
                    handle.hide();
                }
                visible.store(false, Ordering::Relaxed);
            }
        }
    }
}

pub struct State {
    pub usage: Option<Usage>,
    pub error: Option<String>,
    pub updated_at: Option<DateTime<Local>>,
    pub loading: bool,
    pub history: History,
    pub settings: Settings,
    pub key_source: Option<String>,
    pub launch_at_login: Option<rune::LoginItemStatus>,
    pub refresh_tx: Option<std::sync::mpsc::Sender<()>>,
    pub panel: Option<PanelHandle>,
    pub displays: Vec<DisplayInfo>,
    pub show_settings: bool,
    pub tray: Option<Arc<Mutex<Option<Tray>>>>,
    pub widget: Option<anytaskbar::TaskbarWidget>,
}

fn loaded_state(usage: Option<Usage>, error: Option<String>) -> State {
    State {
        usage,
        error,
        updated_at: Some(Local::now()),
        loading: false,
        history: history::load_history(),
        settings: history::load_settings(),
        key_source: Some(r"C:\Users\me\.local\share\opencode\opencode.db".into()),
        launch_at_login: None,
        refresh_tx: None,
        panel: None,
        displays: fake_displays(),
        show_settings: false,
        tray: None,
        widget: None,
    }
}

fn demo_usage() -> Usage {
    let now = Utc::now();
    let rolling = now + chrono::Duration::hours(3) + chrono::Duration::minutes(12);
    let weekly = now + chrono::Duration::days(2) + chrono::Duration::hours(4);
    let monthly = now + chrono::Duration::days(12);
    Usage {
        rolling: Meter {
            status: "ok".into(),
            percent: 31,
            resets_at: rolling.to_rfc3339(),
        },
        weekly: Meter {
            status: "ok".into(),
            percent: 58,
            resets_at: weekly.to_rfc3339(),
        },
        monthly: Meter {
            status: "ok".into(),
            percent: 63,
            resets_at: monthly.to_rfc3339(),
        },
    }
}

fn scene_loaded(s: &mut State) {
    *s = loaded_state(Some(demo_usage()), None);
    let now = Utc::now().timestamp_millis();
    let mut samples = Vec::new();
    for i in (0..48).rev() {
        let t = now - i * 30 * 60 * 1000;
        let x = (48 - i) as f32 / 48.0;
        samples.push(Sample {
            t,
            rolling: (18.0 + 22.0 * x + 4.0 * (x * 6.0).sin()) as u8,
            weekly: (40.0 + 20.0 * x) as u8,
            monthly: (52.0 + 12.0 * x) as u8,
        });
    }
    s.history = History { samples };
    s.settings = Settings::default();
}

fn fake_displays() -> Vec<DisplayInfo> {
    vec![
        DisplayInfo {
            key: r"\\.\DISPLAY1".into(),
            label: "Principal".into(),
            number: None,
            primary: true,
            pos_x: 0.0,
            pos_y: 0.0,
            size_w: 1920.0,
            size_h: 1080.0,
            work_x: 0.0,
            work_y: 0.0,
            work_w: 1920.0,
            work_h: 1032.0,
            scale: 1.0,
            native: None,
        },
        DisplayInfo {
            key: r"\\.\DISPLAY2".into(),
            label: "Écran 2".into(),
            number: Some("2".into()),
            primary: false,
            pos_x: 1920.0,
            pos_y: 0.0,
            size_w: 2560.0,
            size_h: 1440.0,
            work_x: 1920.0,
            work_y: 0.0,
            work_w: 2560.0,
            work_h: 1392.0,
            scale: 1.25,
            native: None,
        },
        DisplayInfo {
            key: r"\\.\DISPLAY3".into(),
            label: "Écran 3".into(),
            number: Some("3".into()),
            primary: false,
            pos_x: -1600.0,
            pos_y: 0.0,
            size_w: 1600.0,
            size_h: 900.0,
            work_x: -1600.0,
            work_y: 0.0,
            work_w: 1600.0,
            work_h: 840.0,
            scale: 1.0,
            native: None,
        },
    ]
}

fn scene_settings(s: &mut State) {
    scene_loaded(s);
    s.show_settings = true;
    s.displays = fake_displays();
    s.settings.opacity = 80;
}

fn scene_light_glass(s: &mut State) {
    scene_loaded(s);
    s.settings.theme = ThemeMode::Light;
    s.settings.opacity = 80;
    s.settings.align_x = AlignX::Start;
    s.settings.align_y = AlignY::Center;
}

fn scene_english(s: &mut State) {
    scene_loaded(s);
    s.settings.language = i18n::Language::En;
}

fn scene_settings_english(s: &mut State) {
    scene_settings(s);
    s.settings.language = i18n::Language::En;
}

fn scene_error(s: &mut State) {
    *s = loaded_state(
        None,
        Some("Clé API refusée (401) : vérifiez votre clé OpenKodo.".into()),
    );
}

fn scene_critical(s: &mut State) {
    scene_loaded(s);
    if let Some(u) = &mut s.usage {
        u.weekly.status = "rate-limited".into();
        u.weekly.percent = 100;
        u.monthly.percent = 88;
    }
}

const SCENES: &[(&str, fn(&mut State))] = &[
    ("loaded", scene_loaded),
    ("error", scene_error),
    ("critical", scene_critical),
    ("settings", scene_settings),
    ("light80", scene_light_glass),
    ("en", scene_english),
    ("settings-en", scene_settings_english),
];

fn init() -> State {
    State {
        usage: None,
        error: None,
        updated_at: None,
        loading: true,
        history: history::load_history(),
        settings: history::load_settings(),
        key_source: None,
        launch_at_login: None,
        refresh_tx: None,
        panel: None,
        displays: Vec::new(),
        show_settings: false,
        tray: None,
        widget: None,
    }
}

static DISPLAYS_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn log_info(message: &str) {
    let dir = history::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let line = format!("{} {message}\n", Local::now().format("%Y-%m-%d %H:%M:%S"));
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("app.log"))
    {
        let _ = file.write_all(line.as_bytes());
    }
}

fn log_error(message: &str) {
    eprintln!("openkodo-quota: {message}");
    if let Some(dir) = history::data_dir().parent() {
        let _ = std::fs::create_dir_all(dir.join("openkodo-quota"));
    }
    let dir = history::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let line = format!("{} {message}\n", Local::now().format("%Y-%m-%d %H:%M:%S"));
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("app.log"))
    {
        let _ = file.write_all(line.as_bytes());
    }
}

fn state_lang(s: &State) -> Lang {
    i18n::resolve(s.settings.language)
}

/// Localized name of a display: "Principal" / "Primary", "Écran 2" / "Display 2".
pub fn display_label(d: &DisplayInfo, lang: Lang) -> String {
    if d.primary {
        return t(lang, "Principal", "Primary").to_string();
    }
    match &d.number {
        Some(number) if lang == Lang::En => format!("Display {number}"),
        Some(number) => format!("Écran {number}"),
        None => format!("{} {}", t(lang, "Écran", "Display"), 2),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Builds the right-click menu from the last known state.
fn build_menu(
    usage: Option<&Usage>,
    settings: &Settings,
    displays: &[DisplayInfo],
    login: Option<rune::LoginItemStatus>,
    lang: Lang,
) -> Vec<TrayItem> {
    let mut items: Vec<TrayItem> = Vec::new();
    match usage {
        Some(usage) => {
            for (label, meter) in [
                (t(lang, "Fenêtre 5 h", "5-hour window"), &usage.rolling),
                (t(lang, "Semaine", "Week"), &usage.weekly),
                (t(lang, "Mois", "Month"), &usage.monthly),
            ] {
                let used = if meter.rate_limited() {
                    100
                } else {
                    meter.used()
                };
                let state = if meter.rate_limited() {
                    t(lang, "limite atteinte", "limit reached").to_string()
                } else if lang == Lang::Fr {
                    format!("reste {} %", 100u8.saturating_sub(used))
                } else {
                    format!("{} % left", 100u8.saturating_sub(used))
                };
                let reset = meter
                    .resets_at()
                    .map(|at| {
                        format!(
                            " · {} {}",
                            t(lang, "réinit. dans", "resets in"),
                            view::until_text(at, lang)
                        )
                    })
                    .unwrap_or_default();
                items.push(TrayItem::action(
                    "open",
                    format!("{label} : {state}{reset}"),
                ));
            }
        }
        None => items.push(
            TrayItem::action(
                "open",
                t(lang, "Aucune donnée pour l'instant", "No data yet"),
            )
            .enabled(false),
        ),
    }
    items.push(TrayItem::Separator);
    items.push(TrayItem::action(
        "open",
        t(lang, "Ouvrir le panneau", "Open panel"),
    ));
    items.push(TrayItem::action(
        "refresh",
        t(lang, "Actualiser", "Refresh"),
    ));
    items.push(TrayItem::Separator);
    if cfg!(not(target_os = "linux")) {
        items.push(TrayItem::submenu(
            t(lang, "Widget sur la barre des tâches", "Taskbar widget"),
            vec![
                TrayItem::check(
                    "widget",
                    t(lang, "Afficher le widget", "Show widget"),
                    settings.taskbar_widget,
                ),
                TrayItem::Separator,
                TrayItem::action("widget:left", t(lang, "Déplacer à gauche", "Move left")),
                TrayItem::action("widget:right", t(lang, "Déplacer à droite", "Move right")),
                TrayItem::action(
                    "widget:reset",
                    t(lang, "Position par défaut", "Reset position"),
                ),
            ],
        ));
    }
    items.push(TrayItem::check(
        "alerts",
        t(lang, "Alertes Windows", "Windows alerts"),
        settings.alerts_enabled,
    ));
    items.push(TrayItem::check(
        "login",
        t(lang, "Lancer au démarrage", "Launch at login"),
        login.is_some_and(|status| status.is_enabled()),
    ));
    items.push(TrayItem::Separator);
    items.push(TrayItem::submenu(
        t(lang, "Thème", "Theme"),
        vec![
            TrayItem::check(
                "theme:system",
                t(lang, "Système", "System"),
                settings.theme == ThemeMode::System,
            ),
            TrayItem::check(
                "theme:light",
                t(lang, "Clair", "Light"),
                settings.theme == ThemeMode::Light,
            ),
            TrayItem::check(
                "theme:dark",
                t(lang, "Sombre", "Dark"),
                settings.theme == ThemeMode::Dark,
            ),
        ],
    ));
    items.push(TrayItem::submenu(
        t(lang, "Opacité", "Opacity"),
        vec![
            TrayItem::check("opacity:100", "100 %", settings.opacity >= 100),
            TrayItem::check("opacity:90", "90 %", settings.opacity == 90),
            TrayItem::check("opacity:80", "80 %", settings.opacity == 80),
            TrayItem::check("opacity:70", "70 %", settings.opacity == 70),
        ],
    ));
    let tray_flags = settings.tray_flags();
    items.push(TrayItem::submenu(
        t(lang, "Fenêtres affichées", "Shown windows"),
        vec![
            TrayItem::check(
                "tray:rolling",
                t(lang, "Fenêtre 5 h", "5-hour window"),
                tray_flags[0],
            ),
            TrayItem::check("tray:weekly", t(lang, "Semaine", "Week"), tray_flags[1]),
            TrayItem::check("tray:monthly", t(lang, "Mois", "Month"), tray_flags[2]),
        ],
    ));
    items.push(TrayItem::submenu(
        "Position",
        vec![
            TrayItem::submenu(
                "Horizontal",
                vec![
                    TrayItem::check(
                        "align-x:start",
                        t(lang, "Gauche", "Left"),
                        settings.align_x == AlignX::Start,
                    ),
                    TrayItem::check(
                        "align-x:center",
                        "Centre",
                        settings.align_x == AlignX::Center,
                    ),
                    TrayItem::check(
                        "align-x:end",
                        t(lang, "Droite", "Right"),
                        settings.align_x == AlignX::End,
                    ),
                ],
            ),
            TrayItem::submenu(
                t(lang, "Vertical", "Vertical"),
                vec![
                    TrayItem::check(
                        "align-y:top",
                        t(lang, "Haut", "Top"),
                        settings.align_y == AlignY::Top,
                    ),
                    TrayItem::check(
                        "align-y:center",
                        "Centre",
                        settings.align_y == AlignY::Center,
                    ),
                    TrayItem::check(
                        "align-y:bottom",
                        t(lang, "Bas", "Bottom"),
                        settings.align_y == AlignY::Bottom,
                    ),
                ],
            ),
        ],
    ));
    let selected = settings
        .screen
        .as_ref()
        .filter(|key| displays.iter().any(|d| d.key.as_str() == key.as_str()))
        .cloned()
        .or_else(|| displays.iter().find(|d| d.primary).map(|d| d.key.clone()))
        .or_else(|| displays.first().map(|d| d.key.clone()));
    let mut screen_items: Vec<TrayItem> = Vec::new();
    if displays.is_empty() {
        screen_items.push(
            TrayItem::action(
                "noop",
                t(lang, "Aucun écran détecté", "No display detected"),
            )
            .enabled(false),
        );
    } else {
        for display in displays {
            screen_items.push(TrayItem::check(
                format!("screen:{}", display.key),
                display_label(display, lang),
                selected.as_deref() == Some(display.key.as_str()),
            ));
        }
    }
    items.push(TrayItem::submenu(
        t(lang, "Écran (panneau + widget)", "Screen (panel + widget)"),
        screen_items,
    ));
    items.push(TrayItem::Separator);
    items.push(
        TrayItem::action("noop", format!("Version {}", env!("CARGO_PKG_VERSION"))).enabled(false),
    );
    items.push(TrayItem::Separator);
    items.push(TrayItem::action("quit", t(lang, "Quitter", "Quit")));
    items
}

/// Rebuilds the tray menu from the current state (after a fetch, a setting change or a display
/// change) so checkmarks and the quota lines stay current.
pub fn sync_menu(s: &mut State) {
    let lang = state_lang(s);
    let menu = build_menu(
        s.usage.as_ref(),
        &s.settings,
        &s.displays,
        s.launch_at_login,
        lang,
    );
    if let Some(slot) = &s.tray
        && let Ok(guard) = slot.lock()
        && let Some(tray) = guard.as_ref()
    {
        // The ring follows the "Afficher dans l'icône" flags right away. While an error is shown
        // the worker owns the icon and tooltip, so keep them.
        if s.error.is_none()
            && let Some(usage) = &s.usage
        {
            let _ = tray.set_icon(icon::tray_icon(
                usage,
                s.settings.warn_at,
                s.settings.critical_at,
                s.settings.tray_flags(),
                lang,
            ));
            tray.set_tooltip(icon::tooltip(usage, lang));
        }
        tray.set_menu(menu);
    }
}

/// Flips one entry of "Afficher dans l'icône". The last enabled window stays enabled.
pub fn toggle_tray_meter(s: &mut State, index: usize) {
    let mut flags = s.settings.tray_flags();
    if index < 3 {
        flags[index] = !flags[index];
    }
    if !flags.iter().any(|&on| on) {
        if index < 3 {
            flags[index] = true;
        }
    }
    s.settings.tray_rolling = flags[0];
    s.settings.tray_weekly = flags[1];
    s.settings.tray_monthly = flags[2];
    history::save_settings(&s.settings);
    sync_widget(s);
    sync_menu(s);
}

/// Applies a right-click menu command that is not open/refresh/quit.
fn menu_action(s: &mut State, id: &str) {
    log_info(&format!("menu_action: {id}"));
    match id {
        "alerts" => {
            s.settings.alerts_enabled = !s.settings.alerts_enabled;
            history::save_settings(&s.settings);
            request_refresh(s);
        }
        "login" => toggle_launch_at_login(s),
        "theme:system" => set_settings(s, |st| st.theme = ThemeMode::System),
        "theme:light" => set_settings(s, |st| st.theme = ThemeMode::Light),
        "theme:dark" => set_settings(s, |st| st.theme = ThemeMode::Dark),
        "opacity:100" => set_settings(s, |st| st.opacity = 100),
        "opacity:90" => set_settings(s, |st| st.opacity = 90),
        "opacity:80" => set_settings(s, |st| st.opacity = 80),
        "opacity:70" => set_settings(s, |st| st.opacity = 70),
        "align-x:start" => move_panel(s, |st| st.align_x = AlignX::Start),
        "align-x:center" => move_panel(s, |st| st.align_x = AlignX::Center),
        "align-x:end" => move_panel(s, |st| st.align_x = AlignX::End),
        "align-y:top" => move_panel(s, |st| st.align_y = AlignY::Top),
        "align-y:center" => move_panel(s, |st| st.align_y = AlignY::Center),
        "align-y:bottom" => move_panel(s, |st| st.align_y = AlignY::Bottom),
        "widget" => {
            s.settings.taskbar_widget = !s.settings.taskbar_widget;
            history::save_settings(&s.settings);
            sync_widget(s);
        }
        "widget:left" => move_widget(s, -24),
        "widget:right" => move_widget(s, 24),
        "widget:reset" => {
            s.settings.widget_offset_x = 12;
            history::save_settings(&s.settings);
            sync_widget(s);
        }
        "tray:rolling" => toggle_tray_meter(s, 0),
        "tray:weekly" => toggle_tray_meter(s, 1),
        "tray:monthly" => toggle_tray_meter(s, 2),
        _ if id.starts_with("screen:") => {
            let key = id.trim_start_matches("screen:").to_string();
            if s.displays.iter().any(|d| d.key == key) {
                s.settings.screen = Some(key);
                history::save_settings(&s.settings);
                apply_position(s);
            }
        }
        _ => {}
    }
    sync_menu(s);
}

pub fn request_refresh(s: &mut State) {
    if let Some(tx) = &s.refresh_tx {
        let _ = tx.send(());
    }
}

/// Shifts the taskbar widget by `delta` points, kept on screen.
pub fn move_widget(s: &mut State, delta: i32) {
    s.settings.widget_offset_x = (s.settings.widget_offset_x + delta).clamp(0, 1600);
    history::save_settings(&s.settings);
    sync_widget(s);
    sync_menu(s);
}

fn set_settings(s: &mut State, change: impl FnOnce(&mut Settings)) {
    change(&mut s.settings);
    history::save_settings(&s.settings);
}

fn move_panel(s: &mut State, change: impl FnOnce(&mut Settings)) {
    set_settings(s, change);
    apply_position(s);
}

/// Enables or disables the Windows "Run" entry for this app.
pub fn toggle_launch_at_login(s: &mut State) {
    let target = !s.launch_at_login.is_some_and(|status| status.is_enabled());
    if let Ok(status) = rune::login_item::set_enabled_with(
        target,
        &rune::LoginItemOptions::new()
            .app_id(APP_ID)
            .display_name("OpenKodo Quota"),
    ) {
        s.launch_at_login = Some(status);
    }
}

/// A GUI-subsystem release binary has no console of its own. When it is started from a terminal
/// (for `--check`, `--probe`, `--set-login`), attach to the parent console so its prints show up
/// there. Launched from Explorer or the Run key, there is no parent console and this does nothing.
#[cfg(all(windows, not(debug_assertions)))]
#[allow(unsafe_code)]
fn attach_parent_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };

    let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
    // SAFETY: Win32 console calls with valid handles and a null-terminated string; any failure
    // just leaves the process without a console, which is the normal GUI case.
    unsafe {
        // A redirected stdout/stderr (pipe or file, for example `--check > out.txt`) is already
        // usable; keep it instead of switching to the parent console.
        let current = GetStdHandle(STD_OUTPUT_HANDLE);
        if !current.is_null() && current != INVALID_HANDLE_VALUE {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            SetStdHandle(STD_OUTPUT_HANDLE, handle);
            SetStdHandle(STD_ERROR_HANDLE, handle);
        }
    }
}

#[cfg(target_os = "linux")]
struct PanelHost {
    panel: PanelHandle,
}

#[cfg(target_os = "linux")]
fn host_init() -> PanelHost {
    PanelHost {
        panel: PanelHandle::Overlay {
            slot: Arc::new(Mutex::new(None)),
            visible: Arc::new(AtomicBool::new(false)),
        },
    }
}

#[cfg(target_os = "linux")]
fn host_view(_: &PanelHost, _: &mut rune::Cx<PanelHost>) -> rune::El {
    rune::el()
}

#[cfg(target_os = "linux")]
fn host_open_args(host: &mut PanelHost, launch: rune::LaunchArgs, _tx: &mut Tx) {
    if launch.args.iter().any(|arg| arg == "--open") {
        log_info("open_panel (open args)");
        host.panel.update(|s: &mut State, _: &mut Tx| open_panel(s));
    }
}

#[cfg(target_os = "linux")]
fn on_panel_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    if !focused {
        LAST_BLUR_MS.store(now_ms(), Ordering::Relaxed);
        close_panel(s, tx);
    }
}

#[cfg(target_os = "linux")]
fn on_panel_displays(
    s: &mut State,
    _event: &rune::DisplayEvent,
    displays: &[rune::Display],
    _tx: &mut Tx,
) {
    s.displays = display_infos(displays);
    open_if_pending(s);
    sync_widget(s);
    sync_menu(s);
}

/// Runs the panel as a layer-shell/override-redirect overlay so COSMIC keeps it on the panel edge.
#[cfg(target_os = "linux")]
fn run_panel_overlay(
    refresh_tx: std::sync::mpsc::Sender<()>,
    refresh_rx: Receiver<()>,
    tray_slot: Arc<Mutex<Option<Tray>>>,
) {
    let panel_slot: Arc<Mutex<Option<OverlayHandle<State>>>> = Arc::new(Mutex::new(None));
    let panel = PanelHandle::Overlay {
        slot: panel_slot.clone(),
        visible: Arc::new(AtomicBool::new(false)),
    };
    let initial = State {
        panel: Some(panel.clone()),
        refresh_tx: Some(refresh_tx.clone()),
        tray: Some(tray_slot.clone()),
        ..init()
    };
    let spec = OverlaySpec::new("OpenKodo", PANEL_SIZE, view::view)
        .interactive(true)
        .release_gpu_when_hidden()
        .options(OverlayOptions {
            placement: Some(OverlayPlacement::Rect {
                x: 0.0,
                y: 0.0,
                width: PANEL_SIZE.0,
                height: PANEL_SIZE.1,
            }),
            display: DisplayTarget::Primary,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            ..Default::default()
        })
        .on_focus(on_panel_focus)
        .on_displays(on_panel_displays)
        .scenes(SCENES);
    let mut app = App::new(AppSpec::<PanelHost> {
        scenes: &[],
        ..AppSpec::new("OpenKodo", PANEL_SIZE, host_init, host_view)
    });
    let overlay = app.overlay(spec, initial);
    if let Ok(mut guard) = panel_slot.lock() {
        *guard = Some(overlay);
    }
    let host_handle = app.handle();
    let panel_for_host = panel.clone();
    app = app
        .init(move || PanelHost {
            panel: panel_for_host.clone(),
        })
        .on_open_args(host_open_args)
        .windowless();
    if !rune::is_headless() {
        let quit_handle = host_handle;
        install_tray(
            &panel,
            Arc::new(move || quit_handle.quit()),
            &tray_slot,
            &refresh_tx,
        );
        spawn_worker(panel, tray_slot.clone(), refresh_rx);
    }
    app.run();
    if let Ok(mut guard) = tray_slot.lock() {
        guard.take();
    }
}

fn main() {
    #[cfg(all(windows, not(debug_assertions)))]
    attach_parent_console();
    PENDING_OPEN.store(
        std::env::args().any(|a| a == "--open"),
        std::sync::atomic::Ordering::Relaxed,
    );

    #[cfg(target_os = "linux")]
    {
        if applet::is_applet() {
            applet::run();
            return;
        }
    }

    if std::env::args().any(|a| a == "--probe") {
        anytaskbar::debug_probe();
        return;
    }
    if std::env::args().any(|a| a == "--check") {
        check_cli();
        return;
    }
    if let Some(pos) = std::env::args().position(|a| a == "--set-login") {
        let on = std::env::args().nth(pos + 1).as_deref() != Some("off");
        set_login_cli(on);
        return;
    }

    let headless = rune::is_headless();
    if !headless {
        // Record panics in app.log: stderr is invisible when launched from Explorer or at login.
        std::panic::set_hook(Box::new(|info| {
            log_error(&format!("panic: {info}"));
        }));
        log_info(&format!("démarrage (pid {})", std::process::id()));
        rune::set_app_id(APP_ID);
        if !rune::single_instance(APP_ID) {
            return;
        }
    }

    let (refresh_tx, refresh_rx) = channel::<()>();
    let tray_slot: Arc<Mutex<Option<Tray>>> = Arc::new(Mutex::new(None));

    #[cfg(target_os = "linux")]
    {
        run_panel_overlay(refresh_tx, refresh_rx, tray_slot);
        return;
    }

    #[cfg(not(target_os = "linux"))]
    {
    let mut app = App::new(AppSpec::<State> {
        scenes: SCENES,
        ..AppSpec::new("OpenKodo", PANEL_SIZE, init, view::view)
    });
    let handle = app.handle();
    let widget_handle = if headless {
        None
    } else {
        Some(anytaskbar::TaskbarWidget::install(
            &mut app,
            anytaskbar::TaskbarOptions::default(),
        ))
    };
    {
        let handle_for_state = handle.clone();
        let refresh_for_state = refresh_tx.clone();
        let tray_for_state = tray_slot.clone();
        let widget_for_state = widget_handle.clone();
        app = app.init(move || State {
            loading: true,
            history: history::load_history(),
            settings: history::load_settings(),
            panel: Some(PanelHandle::Window(handle_for_state.clone())),
            refresh_tx: Some(refresh_for_state.clone()),
            tray: Some(tray_for_state.clone()),
            widget: widget_for_state.clone(),
            ..init()
        });
    }

    app = app
        .window_options(
            WindowOptions::default()
                .visible(false)
                .borderless(true)
                .transparent(true)
                .resizable(false)
                .always_on_top(true)
                .min_size((0.0, 0.0))
                .windows(|w| w.tool_window(true).undecorated_shadow(true)),
        )
        .on_focus(|_s: &mut State, focused: bool, tx: &mut Tx| {
            if !focused {
                LAST_BLUR_MS.store(now_ms(), Ordering::Relaxed);
                tx.close_window();
            }
        })
        .on_displays({
            let displays_handle = handle.clone();
            move |_event: &rune::DisplayEvent, displays: &[rune::Display]| {
                let infos = display_infos(displays);
                displays_handle.update(move |s: &mut State, _: &mut Tx| {
                    s.displays = infos;
                    open_if_pending(s);
                    sync_widget(s);
                    sync_menu(s);
                });
            }
        })
        .on_open_args(|s: &mut State, launch: rune::LaunchArgs, _tx: &mut Tx| {
            if launch.args.iter().any(|arg| arg == "--open") {
                log_info("open_panel (open args)");
                open_panel(s);
            }
        })
        .keep_running()
        .release_gpu_when_closed();

    if !headless {
        // `windowless()` never presents a first frame, so `on_ready` does not fire; build the
        // tray here on the main thread, like the Rune background example.
        let panel = PanelHandle::Window(handle.clone());
        let quit_handle = handle.clone();
        install_tray(
            &panel,
            Arc::new(move || quit_handle.quit()),
            &tray_slot,
            &refresh_tx,
        );
        spawn_worker(panel, tray_slot.clone(), refresh_rx);
        app = app.windowless();
    }

    app.run();

    if let Ok(mut guard) = tray_slot.lock() {
        guard.take();
    }
    }
}

fn install_tray(
    panel: &PanelHandle,
    quit: Arc<dyn Fn() + Send + Sync>,
    tray_slot: &Arc<Mutex<Option<Tray>>>,
    refresh: &std::sync::mpsc::Sender<()>,
) {
    let panel_for_cb = panel.clone();
    let quit_for_cb = quit.clone();
    let slot_for_cb = tray_slot.clone();
    let refresh_for_cb = refresh.clone();
    let initial_settings = history::load_settings();
    let initial_lang = i18n::resolve(initial_settings.language);
    let initial_menu = build_menu(None, &initial_settings, &[], None, initial_lang);
    let spec = TraySpec::new(APP_ID, "OpenKodo", icon::idle_icon())
        .tooltip(format!(
            "OpenKodo — {}",
            t(initial_lang, "chargement…", "loading…")
        ))
        .menu(initial_menu);
    match Tray::new(spec, move |event| match event {
        TrayEvent::Activate { token } => {
            log_info("tray: Activate");
            let _ = token;
            let blurred = {
                let ms = LAST_BLUR_MS.load(Ordering::Relaxed);
                ms != 0 && now_ms().saturating_sub(ms) < 400
            };
            if blurred {
                // The click that just hid the panel through focus loss: keep it hidden.
                return;
            }
            if panel_for_cb.is_visible() {
                panel_for_cb.hide();
            } else {
                let _ = refresh_for_cb.send(());
                panel_for_cb.update(|s: &mut State, _: &mut Tx| open_panel(s));
            }
            let _ = &slot_for_cb;
        }
        TrayEvent::ThemeChanged(_) => {
            panel_for_cb.update(|s: &mut State, _: &mut Tx| sync_widget(s));
        }
        TrayEvent::Menu(id) => {
            log_info(&format!("tray: Menu {id}"));
            match id.as_str() {
                "open" => {
                    let _ = refresh_for_cb.send(());
                    panel_for_cb.update(|s: &mut State, _: &mut Tx| open_panel(s));
                }
                "refresh" => {
                    let _ = refresh_for_cb.send(());
                }
                "quit" => quit_for_cb(),
                "noop" => {}
                other => {
                    let id = other.to_string();
                    panel_for_cb.update(move |s: &mut State, _: &mut Tx| menu_action(s, &id));
                }
            }
        }
        _ => {}
    }) {
        Ok(tray) => {
            if let Ok(mut guard) = tray_slot.lock() {
                *guard = Some(tray);
            }
        }
        Err(err) => log_error(&format!("tray indisponible: {err}")),
    }
}

fn display_infos(displays: &[rune::Display]) -> Vec<DisplayInfo> {
    let mut infos: Vec<DisplayInfo> = displays
        .iter()
        .enumerate()
        .map(|(i, d)| DisplayInfo::from_rune(d, i))
        .collect();
    infos.sort_by_key(|d| (!d.primary, d.work_x as i64, d.work_y as i64));
    infos
}

fn sync_displays(s: &mut State) {
    let displays = rune::displays();
    if displays.is_empty() {
        return;
    }
    s.displays = display_infos(&displays);
}

/// Key of the display the panel should open on: the saved one when still connected, else the
/// primary display, else the first display.
pub fn selected_display_key(s: &State) -> Option<String> {
    if let Some(key) = &s.settings.screen
        && s.displays.iter().any(|d| &d.key == key)
    {
        return Some(key.clone());
    }
    s.displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| s.displays.first())
        .map(|d| d.key.clone())
}

/// Top-left corner of the panel in physical desktop pixels, from the work area of the chosen
/// display (which excludes the taskbar on Windows).
pub fn panel_origin(s: &State) -> (i32, i32) {
    let edge = std::env::var(PANEL_EDGE_ENV).ok();
    let band = std::env::var(PANEL_HEIGHT_ENV)
        .ok()
        .and_then(|value| value.parse::<f64>().ok());
    let align = std::env::var(PANEL_ALIGN_ENV).ok();
    panel_origin_for_edge(s, edge.as_deref(), band, align.as_deref())
}

fn panel_origin_for_edge(
    s: &State,
    edge: Option<&str>,
    band: Option<f64>,
    align: Option<&str>,
) -> (i32, i32) {
    let (wx, wy, ww, wh, px, py, sw, sh, scale) = match chosen_display(s) {
        Some(d) => (
            d.work_x, d.work_y, d.work_w, d.work_h, d.pos_x, d.pos_y, d.size_w, d.size_h,
            d.scale,
        ),
        None => (0.0, 0.0, 1920.0, 1040.0, 0.0, 0.0, 1920.0, 1080.0, 1.0),
    };
    let pw = PANEL_SIZE.0 as f64 * scale;
    let ph = PANEL_SIZE.1 as f64 * scale;
    let gap = 8.0 * scale;
    let align_x = match align {
        Some("start") => AlignX::Start,
        Some("center") => AlignX::Center,
        Some("end") => AlignX::End,
        _ => s.settings.align_x,
    };
    let mut x = match align_x {
        AlignX::Start => wx + gap,
        AlignX::Center => wx + (ww - pw) / 2.0,
        AlignX::End => wx + ww - pw - gap,
    };
    let mut y = match s.settings.align_y {
        AlignY::Top => wy + gap,
        AlignY::Center => wy + (wh - ph) / 2.0,
        AlignY::Bottom => wy + wh - ph - gap,
    };
    // An applet on a COSMIC panel sits on that edge; keep the panel window against it. The work
    // area may already exclude the panel, so add the band only when it still covers the edge.
    let band = band.unwrap_or(0.0) * scale;
    match edge {
        Some("Top") => y = if wy > py { wy } else { py + band } + gap,
        Some("Bottom") => y = if wy + wh < py + sh { wy + wh } else { py + sh - band } - ph - gap,
        Some("Left") => x = if wx > px { wx } else { px + band } + gap,
        Some("Right") => x = if wx + ww < px + sw { wx + ww } else { px + sw - band } - pw - gap,
        _ => {}
    }
    (x.round() as i32, y.round() as i32)
}

/// Moves the panel to physical desktop pixels: window position or overlay placement.
fn place_panel(handle: &PanelHandle, s: &State, x: i32, y: i32) {
    match handle {
        PanelHandle::Window(window) => window.set_position((x, y)),
        PanelHandle::Overlay { slot, .. } => {
            let Some(overlay) = slot.lock().ok().and_then(|guard| guard.clone()) else {
                return;
            };
            let Some(display) = chosen_display(s) else {
                return;
            };
            let target = display
                .native
                .map(DisplayTarget::Native)
                .unwrap_or(DisplayTarget::Primary);
            overlay.set_display(target);
            overlay.set_placement(Some(OverlayPlacement::Rect {
                x: ((x as f64 - display.pos_x) / display.scale) as f32,
                y: ((y as f64 - display.pos_y) / display.scale) as f32,
                width: PANEL_SIZE.0,
                height: PANEL_SIZE.1,
            }));
        }
    }
}

/// Hides the panel and records that it is closed.
pub fn close_panel(s: &mut State, tx: &mut Tx) {
    if let Some(panel) = &s.panel {
        panel.hide();
        panel.set_visible(false);
    }
    tx.close_window();
}

/// Moves the open panel when the position or screen settings change in the settings page.
pub fn apply_position(s: &State) {
    if s.displays.is_empty() {
        return;
    }
    if let Some(handle) = &s.panel {
        let (x, y) = panel_origin(s);
        place_panel(handle, s, x, y);
    }
    sync_widget(s);
}

fn chosen_display(s: &State) -> Option<&DisplayInfo> {
    s.settings
        .screen
        .as_ref()
        .and_then(|key| s.displays.iter().find(|d| &d.key == key))
        .or_else(|| s.displays.iter().find(|d| d.primary))
        .or_else(|| s.displays.first())
}

/// Display geometry as the widget host needs it.
fn geometry(d: &DisplayInfo) -> anytaskbar::DisplayGeometry {
    anytaskbar::DisplayGeometry {
        pos_x: d.pos_x,
        pos_y: d.pos_y,
        size_w: d.size_w,
        size_h: d.size_h,
        work_x: d.work_x,
        work_y: d.work_y,
        work_w: d.work_w,
        work_h: d.work_h,
        scale: d.scale,
        native: d.native.clone(),
    }
}

/// Maps a quota severity to the widget's palette.
fn widget_severity(severity: Severity) -> anytaskbar::Severity {
    match severity {
        Severity::Ok => anytaskbar::Severity::Ok,
        Severity::Warn => anytaskbar::Severity::Warn,
        Severity::Critical => anytaskbar::Severity::Critical,
    }
}

/// Builds the shared anytaskbar widget state from the quota data. Used by the desktop widget
/// and by the COSMIC panel applet.
pub(crate) fn make_widget_state(
    usage: Option<&Usage>,
    error: Option<&str>,
    settings: &Settings,
    lang: Lang,
    on_press: Option<anytaskbar::OnPress>,
) -> anytaskbar::WidgetState {
    let flags = settings.tray_flags();
    let mut entries = Vec::new();
    let mut placeholder: Option<&'static str> = None;
    if error.is_some() {
        placeholder = Some("indisponible");
    } else if let Some(usage) = usage {
        let meters = [
            (&usage.rolling, Window::Rolling),
            (&usage.weekly, Window::Weekly),
            (&usage.monthly, Window::Monthly),
        ];
        let meter_used = |meter: &Meter| {
            if meter.rate_limited() {
                100
            } else {
                meter.used()
            }
        };
        let enabled: Vec<(usize, &Meter, Window)> = meters
            .into_iter()
            .enumerate()
            .filter(|(i, _)| flags[*i])
            .map(|(i, (meter, window))| (i, meter, window))
            .collect();
        // A full window blocks the shorter ones: hide those. Longer windows stay, since their
        // quota still matters. A full window shows when it resets instead of 100 %.
        let blocker = enabled
            .iter()
            .copied()
            .filter(|&(_, meter, _)| meter_used(meter) >= 100)
            .max_by_key(|&(index, meter, _)| (meter.resets_at(), index));
        let first_shown = blocker.map_or(0, |(index, _, _)| index);
        for (index, meter, window) in enabled {
            if index < first_shown {
                continue;
            }
            let used_pct = meter_used(meter);
            let full = used_pct >= 100;
            let value = if full {
                meter
                    .resets_at()
                    .map(|at| view::until_text(at, lang))
                    .unwrap_or_else(|| "100 %".to_string())
            } else {
                format!("{} %", used_pct)
            };
            let severity = if full {
                anytaskbar::Severity::Critical
            } else {
                widget_severity(Severity::for_percent(
                    used_pct,
                    meter.rate_limited(),
                    settings.warn_at,
                    settings.critical_at,
                ))
            };
            entries.push(anytaskbar::Entry {
                badge: window_badge(lang, window).to_string(),
                value,
                severity,
            });
        }
    } else {
        placeholder = Some("chargement…");
    }
    let placeholder = placeholder.map(|key| match key {
        "indisponible" => t(lang, "indisponible", "unavailable").to_string(),
        _ => t(lang, "chargement…", "loading…").to_string(),
    });
    anytaskbar::WidgetState {
        title: Some("Kodo".to_string()),
        entries,
        placeholder,
        dark: false,
        on_press,
        press_label: Some(t(lang, "Ouvrir OpenKodo", "Open OpenKodo").to_string()),
    }
}

fn build_widget_state(s: &State) -> anytaskbar::WidgetState {
    let lang = state_lang(s);
    let on_press: Option<anytaskbar::OnPress> = s.panel.clone().map(|handle| {
        Arc::new(move || {
            handle.update(|s: &mut State, _: &mut Tx| open_panel_from_widget(s));
        }) as anytaskbar::OnPress
    });
    make_widget_state(
        s.usage.as_ref(),
        s.error.as_deref(),
        &s.settings,
        lang,
        on_press,
    )
}

/// Moves, updates and shows/hides the taskbar widget from the current state.
pub fn sync_widget(s: &State) {
    let Some(widget) = &s.widget else { return };
    let enabled = s.settings.taskbar_widget;
    widget.set_enabled(enabled);
    if !enabled {
        return;
    }
    let Some(display) = chosen_display(s) else {
        widget.hide();
        return;
    };
    widget.present(
        &geometry(display),
        s.settings.widget_offset_x as f32,
        build_widget_state(s),
    );
}

/// Top-left corner of the panel when it opens from a click on the taskbar widget: just above the
/// widget (below it when the taskbar is at the top), left-aligned with it and kept inside the work
/// area.
pub fn panel_origin_at_widget(s: &State) -> Option<(i32, i32)> {
    let display = chosen_display(s)?;
    let scale = display.scale;
    let (wx, wy) = s
        .widget
        .as_ref()
        .and_then(|widget| widget.last_origin())
        .unwrap_or_else(|| {
            anytaskbar::widget_origin(
                &geometry(display),
                anytaskbar::WIDGET_HEIGHT,
                s.settings.widget_offset_x as f32,
            )
        });
    let panel_w = PANEL_SIZE.0 as f64 * scale;
    let panel_h = PANEL_SIZE.1 as f64 * scale;
    let gap = 8.0 * scale;
    let widget_x = display.pos_x + wx as f64 * scale;
    let widget_top = display.pos_y + wy as f64 * scale;
    let widget_h = anytaskbar::WIDGET_HEIGHT as f64 * scale;

    let min_x = display.work_x + 4.0 * scale;
    let max_x = (display.work_x + display.work_w - panel_w - 4.0 * scale).max(min_x);
    let x = widget_x.clamp(min_x, max_x);

    let work_top = display.work_y + 4.0 * scale;
    let work_bottom = display.work_y + display.work_h - 4.0 * scale;
    let above = widget_top - gap - panel_h;
    let below = widget_top + widget_h + gap;
    let y = if widget_top + widget_h / 2.0 >= display.work_y + display.work_h / 2.0 {
        above
            .max(work_top)
            .min((work_bottom - panel_h).max(work_top))
    } else {
        below
            .min((work_bottom - panel_h).max(work_top))
            .max(work_top)
    };
    Some((x.round() as i32, y.round() as i32))
}

/// Opens the panel requested by `--open` once the UI thread knows the displays.
fn open_if_pending(s: &mut State) {
    if PENDING_OPEN.load(std::sync::atomic::Ordering::Relaxed) && !s.displays.is_empty() {
        PENDING_OPEN.store(false, std::sync::atomic::Ordering::Relaxed);
        open_panel(s);
    }
}

fn open_panel(s: &mut State) {
    log_info("open_panel");
    sync_displays(s);
    s.show_settings = false;
    sync_menu(s);
    if s.displays.is_empty() {
        PENDING_OPEN.store(true, Ordering::Relaxed);
        return;
    }
    if let Some(handle) = s.panel.clone() {
        let (x, y) = panel_origin(s);
        place_panel(&handle, s, x, y);
        handle.open();
    }
}

/// Opens the panel from a click on the taskbar widget: next to the widget instead of the corner.
pub fn open_panel_from_widget(s: &mut State) {
    log_info("open_panel (widget)");
    sync_displays(s);
    s.show_settings = false;
    sync_menu(s);
    if let Some(handle) = s.panel.clone() {
        let (x, y) = panel_origin_at_widget(s).unwrap_or_else(|| panel_origin(s));
        place_panel(&handle, s, x, y);
        handle.open();
    }
}

fn update_tray(
    tray_slot: &Arc<Mutex<Option<Tray>>>,
    usage: &Usage,
    settings: &Settings,
    lang: Lang,
) {
    if let Ok(guard) = tray_slot.lock()
        && let Some(tray) = guard.as_ref()
    {
        let _ = tray.set_icon(icon::tray_icon(
            usage,
            settings.warn_at,
            settings.critical_at,
            settings.tray_flags(),
            lang,
        ));
        tray.set_tooltip(icon::tooltip(usage, lang));
    }
}

fn update_tray_error(tray_slot: &Arc<Mutex<Option<Tray>>>, error: &str) {
    if let Ok(guard) = tray_slot.lock()
        && let Some(tray) = guard.as_ref()
    {
        let _ = tray.set_icon(icon::idle_icon());
        let short: String = error.chars().take(90).collect();
        tray.set_tooltip(format!("OpenKodo — {short}"));
    }
}

/// Formats a usage API failure in the interface language.
fn api_error(err: &FetchError, lang: Lang) -> String {
    match err {
        FetchError::Network(e) => {
            format!("{}{e}", t(lang, "Requête échouée: ", "Request failed: "))
        }
        FetchError::Body(e) => format!(
            "{}{e}",
            t(
                lang,
                "Lecture de la réponse échouée: ",
                "Reading the response failed: "
            )
        ),
        FetchError::Refused => {
            t(lang, "clé API refusée (401)", "API key refused (401)").to_string()
        }
        FetchError::NoSubscription => t(
            lang,
            "cette clé n'a pas d'abonnement OpenKodo actif (403)",
            "this key has no active OpenKodo subscription (403)",
        )
        .to_string(),
        FetchError::UnexpectedStatus(code) => format!(
            "{} — HTTP {code}",
            t(
                lang,
                "réponse inattendue du serveur",
                "unexpected response from the server"
            )
        ),
        FetchError::BadJson(e) => {
            format!(
                "{}{e}",
                t(lang, "Réponse JSON invalide: ", "Invalid JSON response: ")
            )
        }
    }
}

fn spawn_worker(handle: PanelHandle, tray_slot: Arc<Mutex<Option<Tray>>>, rx: Receiver<()>) {
    let spawned = std::thread::Builder::new().name("quota-poll".into()).spawn(move || {
        if let Err(err) = rune_notify::register(&Identity::new(APP_ID, "OpenKodo")) {
            eprintln!("openkodo-quota: notification register ignoré: {err}");
        }
        handle.update(|s: &mut State, _: &mut Tx| {
            sync_displays(s);
            open_if_pending(s);
        });
        let mut history = history::load_history();
        let mut alerts = history::load_alert_state();
        let login_status = rune::login_item::status_with(
            &rune::LoginItemOptions::new().app_id(APP_ID).display_name("OpenKodo Quota"),
        );

        loop {
            let settings = history::load_settings();
            let lang = i18n::resolve(settings.language);
            let mut usage_out: Option<Usage> = None;
            let mut error_out: Option<String> = None;
            let mut source_out: Option<String> = None;

            match openkodo::find_key() {
                None => {
                    error_out = Some(
                        t(
                            lang,
                            "Clé OpenKodo introuvable. Connectez-vous avec `ok auth login` ou définissez OPENKODO_API_KEY.",
                            "OpenKodo key not found. Sign in with `ok auth login` or set OPENKODO_API_KEY.",
                        )
                        .into(),
                    );
                }
                Some(found) => {
                    source_out = Some(found.source.clone());
                    match openkodo::fetch(&found.key) {
                        Ok(usage) => {
                            history.push(usage.rolling.used(), usage.weekly.used(), usage.monthly.used());
                            history::save_history(&history);
                            if settings.alerts_enabled {
                                let notes = plan_notifications(&usage, &settings, &mut alerts, lang);
                                history::save_alert_state(&alerts);
                                for (id, title, body) in notes {
                                    let note = Notification::new(id, title).body(body).sound(true);
                                    rune_notify::post(&note);
                                }
                            }
                            update_tray(&tray_slot, &usage, &settings, lang);
                            usage_out = Some(usage);
                        }
                        Err(err) => {
                            let message = api_error(&err, lang);
                            error_out = Some(message.clone());
                            update_tray_error(&tray_slot, &message);
                        }
                    }
                }
            }
            if error_out.is_some() && source_out.is_none() {
                update_tray_error(&tray_slot, error_out.as_deref().unwrap_or("erreur"));
            }

            let missing_key = source_out.is_none();
            let wait_secs = if missing_key { 60 } else { settings.poll_secs.clamp(30, 3600) };
            let history_clone = history.clone();
            let updated = Local::now();
            handle.update(move |s: &mut State, _: &mut Tx| {
                if let Some(usage) = usage_out {
                    s.usage = Some(usage);
                }
                s.error = error_out;
                s.history = history_clone;
                s.updated_at = Some(updated);
                s.loading = false;
                s.key_source = source_out;
                if s.launch_at_login.is_none() {
                    s.launch_at_login = Some(login_status);
                }
                // Runs on the UI thread, where `rune::displays()` knows the connected screens.
                sync_displays(s);
                open_if_pending(s);
                sync_widget(s);
                if !s.displays.is_empty() && !DISPLAYS_LOGGED.swap(true, Ordering::Relaxed) {
                    let names: Vec<String> = s
                        .displays
                        .iter()
                        .map(|d| {
                            format!(
                                "{} key={:?} work=({:.0},{:.0} {:.0}x{:.0}) size=({:.0},{:.0} {:.0}x{:.0}) @{} primary={}",
                                d.label, d.key, d.work_x, d.work_y, d.work_w, d.work_h,
                                d.pos_x, d.pos_y, d.size_w, d.size_h, d.scale, d.primary
                            )
                        })
                        .collect();
                    log_info(&format!("écrans détectés: {}", names.join(" | ")));
                }
                sync_menu(s);
            });

            match rx.recv_timeout(Duration::from_secs(wait_secs)) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    if let Err(err) = spawned {
        log_error(&format!("impossible de démarrer le sondage: {err}"));
    }
}

/// Returns (notification id, title, body) for every threshold newly crossed.
fn plan_notifications(
    usage: &Usage,
    settings: &Settings,
    alerts: &mut AlertState,
    lang: Lang,
) -> Vec<(String, String, String)> {
    let meters: [(&str, &str, &Meter); 3] = [
        ("rolling", t(lang, "5 h", "5 h"), &usage.rolling),
        ("weekly", t(lang, "semaine", "week"), &usage.weekly),
        ("monthly", t(lang, "mois", "month"), &usage.monthly),
    ];
    let mut out = Vec::new();
    for (key, label, meter) in meters {
        let used = if meter.rate_limited() {
            100
        } else {
            meter.used()
        };
        let level = if used >= settings.critical_at {
            settings.critical_at
        } else if used >= settings.warn_at {
            settings.warn_at
        } else {
            0
        };
        let resets_at = meter
            .resets_at()
            .map(|d| d.to_rfc3339())
            .unwrap_or_default();
        if level == 0 {
            alerts.meters.remove(key);
            continue;
        }
        let already = alerts
            .meters
            .get(key)
            .is_some_and(|mark| mark.resets_at == resets_at && mark.level >= level);
        if already {
            continue;
        }
        alerts
            .meters
            .insert(key.to_string(), AlertMark { resets_at, level });
        let title = if level >= settings.critical_at {
            if lang == Lang::Fr {
                format!("OpenKodo : quota {label} presque épuisé")
            } else {
                format!("OpenKodo: {label} quota almost used up")
            }
        } else if lang == Lang::Fr {
            format!("OpenKodo : quota {label} à {used} %")
        } else {
            format!("OpenKodo: {label} quota at {used} %")
        };
        let reset = meter
            .resets_at()
            .map(|at| {
                if lang == Lang::Fr {
                    format!("Réinitialisation dans {}.", view::until_text(at, lang))
                } else {
                    format!("Resets in {}.", view::until_text(at, lang))
                }
            })
            .unwrap_or_default();
        let body = if lang == Lang::Fr {
            format!("{used} % du quota utilisé. {reset}")
        } else {
            format!("{used} % of the quota used. {reset}")
        };
        let body = body.trim().to_string();
        out.push((format!("openkodo-{key}"), title, body));
    }
    out
}

fn set_login_cli(on: bool) {
    let options = rune::LoginItemOptions::new()
        .app_id(APP_ID)
        .display_name("OpenKodo Quota");
    match rune::login_item::set_enabled_with(on, &options) {
        Ok(status) => println!(
            "Lancement au démarrage : {:?} (actif : {})",
            status,
            status.is_enabled()
        ),
        Err(err) => {
            println!("Échec : {err}");
            std::process::exit(1);
        }
    }
}

fn check_cli() {
    let lang = i18n::resolve(history::load_settings().language);
    match openkodo::find_key() {
        None => {
            println!(
                "{}",
                t(
                    lang,
                    "Aucune clé OpenKodo trouvée (OPENKODO_API_KEY, ~/.config/openkodo/config.json, opencode.db ou auth.json).",
                    "No OpenKodo key found (OPENKODO_API_KEY, ~/.config/openkodo/config.json, opencode.db or auth.json)."
                )
            );
            std::process::exit(1);
        }
        Some(found) => {
            println!("{}: {}", t(lang, "Clé trouvée", "Key found"), found.source);
            match openkodo::fetch(&found.key) {
                Ok(usage) => {
                    println!(
                        "{:<10}: {:>3} % {} ({})",
                        t(lang, "5 h", "5 h"),
                        usage.rolling.used(),
                        t(lang, "utilisé", "used"),
                        show_reset(&usage.rolling, lang)
                    );
                    println!(
                        "{:<10}: {:>3} % {} ({})",
                        t(lang, "Semaine", "Week"),
                        usage.weekly.used(),
                        t(lang, "utilisé", "used"),
                        show_reset(&usage.weekly, lang)
                    );
                    println!(
                        "{:<10}: {:>3} % {} ({})",
                        t(lang, "Mois", "Month"),
                        usage.monthly.used(),
                        t(lang, "utilisé", "used"),
                        show_reset(&usage.monthly, lang)
                    );
                }
                Err(err) => {
                    println!(
                        "{}: {}",
                        t(lang, "Erreur API", "API error"),
                        api_error(&err, lang)
                    );
                    std::process::exit(1);
                }
            }
        }
    }
}

fn show_reset(meter: &Meter, lang: Lang) -> String {
    match meter.resets_at() {
        Some(at) => format!(
            "{} {}",
            t(lang, "reset dans", "resets in"),
            view::until_text(at, lang)
        ),
        None => meter.resets_at.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;
    use crate::icon::Severity;
    use rune::{Env, Runtime};

    fn demo_state() -> State {
        let mut s = loaded_state(Some(demo_usage()), None);
        let now = Utc::now().timestamp_millis();
        s.history = History {
            samples: (0..24)
                .map(|i| Sample {
                    t: now - (24 - i) * 3_600_000,
                    rolling: 10 + i as u8,
                    weekly: 40 + i as u8,
                    monthly: 55 + i as u8,
                })
                .collect(),
        };
        s
    }

    #[test]
    fn renders_three_meters_and_chart() {
        let mut rt = Runtime::new(demo_state(), view::view, PANEL_SIZE, Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(rt.find("rolling").is_some(), "5h card");
        assert!(rt.find("weekly").is_some(), "weekly card");
        assert!(rt.find("monthly").is_some(), "monthly card");
        assert!(rt.find("history-chart").is_some(), "history chart");
        assert!(rt.find("alerts-toggle").is_some(), "alerts switch");
        assert!(rt.find("login-toggle").is_some(), "login switch");
    }

    #[test]
    fn panel_origin_follows_alignment_and_screen() {
        let mut s = loaded_state(Some(demo_usage()), None);
        s.displays = fake_displays();

        // Primary work area 1920x1032 at (0, 0), panel 360x652 at scale 1, gap 8.
        s.settings.align_x = AlignX::End;
        s.settings.align_y = AlignY::Bottom;
        s.settings.screen = None;
        assert_eq!(panel_origin(&s), (1920 - 360 - 8, 1032 - 652 - 8));

        s.settings.align_x = AlignX::Start;
        s.settings.align_y = AlignY::Top;
        assert_eq!(panel_origin(&s), (8, 8));

        s.settings.align_x = AlignX::Center;
        s.settings.align_y = AlignY::Center;
        assert_eq!(panel_origin(&s), ((1920 - 360) / 2, (1032 - 652) / 2));

        // Second screen: 2560x1392 work area at x=1920, scale 1.25 -> panel 450x815, gap 10.
        s.settings.screen = Some(r"\\.\DISPLAY2".into());
        s.settings.align_x = AlignX::Start;
        s.settings.align_y = AlignY::Bottom;
        assert_eq!(
            panel_origin(&s),
            (1920 + 10, (1392.0_f64 - 652.0 * 1.25 - 10.0).round() as i32)
        );

        // A saved screen that was unplugged falls back to the primary display.
        s.settings.screen = Some(r"\\.\DISPLAY9".into());
        assert_eq!(selected_display_key(&s), Some(r"\\.\DISPLAY1".to_string()));
    }

    #[test]
    fn panel_origin_attaches_to_the_cosmic_panel_edge() {
        let mut s = loaded_state(Some(demo_usage()), None);
        s.displays = fake_displays();
        s.settings.align_x = AlignX::End;
        s.settings.align_y = AlignY::Bottom;

        // Top panel (32 pt): the window sits just below the top bar, keeping the horizontal alignment.
        assert_eq!(
            panel_origin_for_edge(&s, Some("Top"), Some(32.0), None),
            (1920 - 360 - 8, 40)
        );
        // The fake work area already stops above the bottom edge, so do not add the band twice.
        assert_eq!(
            panel_origin_for_edge(&s, Some("Bottom"), Some(32.0), None),
            (1920 - 360 - 8, 1032 - 652 - 8)
        );

        s.settings.align_x = AlignX::Start;
        s.settings.align_y = AlignY::Top;
        assert_eq!(
            panel_origin_for_edge(&s, Some("Left"), Some(32.0), None),
            (40, 8)
        );
        assert_eq!(
            panel_origin_for_edge(&s, Some("Right"), Some(32.0), None),
            (1920 - 32 - 360 - 8, 8)
        );

        // The panel follows the COSMIC applet wing even when the saved alignment says otherwise.
        assert_eq!(
            panel_origin_for_edge(&s, Some("Top"), Some(32.0), Some("start")),
            (8, 40)
        );
    }

    #[test]
    fn panel_opening_from_the_widget_sits_next_to_it() {
        let mut s = loaded_state(Some(demo_usage()), None);
        s.settings = Settings::default();
        s.displays = fake_displays();
        s.settings.widget_offset_x = 256;

        // Primary 1920x1032 work area, panel 360x652 (scale 1): left edge on the widget (256),
        // bottom 4 px above the work area bottom (1032 - 4 - 652 = 376).
        assert_eq!(panel_origin_at_widget(&s), Some((256, 376)));

        // Near the right edge, the panel shifts left to stay inside the work area.
        s.settings.widget_offset_x = 1700;
        assert_eq!(panel_origin_at_widget(&s), Some((1920 - 360 - 4, 376)));

        // Second screen (scale 1.25): widget at 1920 + 340, panel 450x815 above the bar.
        s.settings.widget_offset_x = 340;
        s.settings.screen = Some(r"\\.\DISPLAY2".into());
        let (x, y) = panel_origin_at_widget(&s).unwrap();
        assert_eq!(x, 1920 + (340.0_f64 * 1.25).round() as i32);
        // Fake Écran 2: work 2560x1392 at scale 1.25 -> widget top at 1397 px, panel 815 tall,
        // so it opens just above the widget (1397 - 10 - 815 = 572).
        assert_eq!(y, 572);
    }

    #[test]
    fn settings_page_renders_theme_opacity_position_and_screens() {
        let mut state = loaded_state(Some(demo_usage()), None);
        state.show_settings = true;
        state.displays = fake_displays();
        let mut rt = Runtime::new(state, view::view, PANEL_SIZE, Env::new(true, 2.0));
        rt.frame(0.0);
        for key in [
            "theme-0",
            "theme-1",
            "theme-2",
            "opacity-0",
            "opacity-1",
            "opacity-2",
            "opacity-3",
            "align-x-0",
            "align-x-1",
            "align-x-2",
            "align-y-0",
            "align-y-1",
            "align-y-2",
            "screen-0",
            "screen-1",
            "screen-2",
            "settings-back",
            "tray-rolling-toggle",
            "tray-weekly-toggle",
            "tray-monthly-toggle",
            "taskbar-widget-toggle",
            "widget-offset-left",
            "widget-offset-right",
            "language-0",
            "language-1",
            "language-2",
        ] {
            assert!(rt.find(key).is_some(), "missing {key}");
        }
        assert!(
            rt.find("rolling").is_none(),
            "settings page replaces the quota cards"
        );
    }

    #[test]
    fn settings_round_trip_in_json() {
        let settings = Settings {
            theme: ThemeMode::Dark,
            opacity: 80,
            align_x: AlignX::Center,
            align_y: AlignY::Top,
            screen: Some(r"\\.\DISPLAY2".into()),
            ..Settings::default()
        };
        let settings = Settings {
            language: Language::En,
            ..settings
        };
        let text = serde_json::to_string(&settings).unwrap();
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.theme, ThemeMode::Dark);
        assert_eq!(back.language, Language::En);
        assert_eq!(back.opacity, 80);
        assert_eq!(back.align_x, AlignX::Center);
        assert_eq!(back.align_y, AlignY::Top);
        assert_eq!(back.screen.as_deref(), Some(r"\\.\DISPLAY2"));

        // Older settings files without the new keys still load with defaults.
        let legacy = r#"{"poll_secs":300,"alerts_enabled":true,"warn_at":80,"critical_at":95,"chart_range_7d":false}"#;
        let old: Settings = serde_json::from_str(legacy).unwrap();
        assert_eq!(old.opacity, 100);
        assert_eq!(old.theme, ThemeMode::System);
        assert_eq!(old.align_x, AlignX::End);
        assert_eq!(old.align_y, AlignY::Bottom);
        assert_eq!(old.screen, None);
        assert!(old.taskbar_widget);
        assert_eq!(old.widget_offset_x, 12);
        assert_eq!(old.language, Language::Auto);
    }

    fn find_item<'a>(items: &'a [TrayItem], id: &str) -> Option<&'a TrayItem> {
        for item in items {
            match item {
                TrayItem::Action { id: item_id, .. } | TrayItem::Check { id: item_id, .. }
                    if item_id == id =>
                {
                    return Some(item);
                }
                TrayItem::Submenu {
                    items: children, ..
                } => {
                    if let Some(found) = find_item(children, id) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn is_checked(item: &TrayItem) -> bool {
        matches!(item, TrayItem::Check { checked: true, .. })
    }

    #[test]
    fn tray_menu_mirrors_state_and_has_submenus() {
        let settings = Settings {
            theme: ThemeMode::Dark,
            opacity: 80,
            align_x: AlignX::Center,
            align_y: AlignY::Top,
            screen: Some(r"\\.\DISPLAY2".into()),
            alerts_enabled: false,
            ..Settings::default()
        };
        let usage = demo_usage();
        let displays = fake_displays();
        let menu = build_menu(
            Some(&usage),
            &settings,
            &displays,
            Some(rune::LoginItemStatus::Enabled),
            Lang::Fr,
        );

        // The three quota lines come first, then the actions.
        for (i, expected) in ["reste 69 %", "reste 42 %", "reste 37 %"]
            .iter()
            .enumerate()
        {
            let TrayItem::Action { label, enabled, .. } = &menu[i] else {
                panic!("entry {i} should be an action");
            };
            assert!(label.contains(expected), "line {i}: {label}");
            assert!(*enabled);
        }
        assert!(matches!(&menu[1], TrayItem::Action { label, .. } if label.contains("Semaine")));

        assert!(matches!(
            find_item(&menu, "open"),
            Some(TrayItem::Action { .. })
        ));
        assert!(matches!(
            find_item(&menu, "refresh"),
            Some(TrayItem::Action { .. })
        ));
        assert!(matches!(
            find_item(&menu, "quit"),
            Some(TrayItem::Action { .. })
        ));

        assert!(!is_checked(find_item(&menu, "alerts").unwrap()));
        assert!(is_checked(find_item(&menu, "login").unwrap()));
        if cfg!(not(target_os = "linux")) {
            assert!(is_checked(find_item(&menu, "widget").unwrap()));
        }

        assert!(is_checked(find_item(&menu, "theme:dark").unwrap()));
        assert!(!is_checked(find_item(&menu, "theme:light").unwrap()));
        assert!(is_checked(find_item(&menu, "opacity:80").unwrap()));
        assert!(!is_checked(find_item(&menu, "opacity:100").unwrap()));
        assert!(is_checked(find_item(&menu, "align-x:center").unwrap()));
        assert!(!is_checked(find_item(&menu, "align-x:end").unwrap()));
        assert!(is_checked(find_item(&menu, "align-y:top").unwrap()));

        assert!(is_checked(
            find_item(&menu, r"screen:\\.\DISPLAY2").unwrap()
        ));
        assert!(!is_checked(
            find_item(&menu, r"screen:\\.\DISPLAY1").unwrap()
        ));

        // "Afficher dans l'icône" checkboxes follow the tray flags.
        assert!(is_checked(find_item(&menu, "tray:rolling").unwrap()));
        assert!(is_checked(find_item(&menu, "tray:weekly").unwrap()));
        assert!(is_checked(find_item(&menu, "tray:monthly").unwrap()));

        // Nested submenu: Position > Horizontal > Gauche.
        let position = menu.iter().find_map(|item| match item {
            TrayItem::Submenu { label, items, .. } if label == "Position" => Some(items),
            _ => None,
        });
        let position = position.expect("Position submenu");
        assert!(matches!(&position[0], TrayItem::Submenu { label, .. } if label == "Horizontal"));
        assert!(matches!(&position[1], TrayItem::Submenu { label, .. } if label == "Vertical"));
    }

    #[test]
    fn tray_flags_fall_back_to_all_when_empty() {
        let settings = Settings {
            tray_rolling: false,
            tray_weekly: false,
            tray_monthly: false,
            ..Settings::default()
        };
        assert_eq!(settings.tray_flags(), [true, true, true]);

        let menu = build_menu(None, &settings, &[], None, Lang::Fr);
        assert!(is_checked(find_item(&menu, "tray:rolling").unwrap()));
        assert!(is_checked(find_item(&menu, "tray:weekly").unwrap()));
        assert!(is_checked(find_item(&menu, "tray:monthly").unwrap()));
    }

    #[test]
    fn toggling_tray_meters_keeps_at_least_one() {
        let mut s = loaded_state(Some(demo_usage()), None);
        s.settings = Settings::default();
        s.settings.tray_rolling = true;
        s.settings.tray_weekly = false;
        s.settings.tray_monthly = false;
        // Turning off the only enabled window leaves it enabled.
        crate::toggle_tray_meter(&mut s, 0);
        assert_eq!(s.settings.tray_flags(), [true, false, false]);
        // Turning on another one works.
        crate::toggle_tray_meter(&mut s, 2);
        assert_eq!(s.settings.tray_flags(), [true, false, true]);
        // Turning one off works while another stays on.
        crate::toggle_tray_meter(&mut s, 0);
        assert_eq!(s.settings.tray_flags(), [false, false, true]);
    }

    #[test]
    fn widget_shows_selected_windows_and_colors() {
        let mut s = loaded_state(Some(demo_usage()), None);
        s.settings = Settings {
            language: Language::Fr,
            ..Settings::default()
        };
        s.error = None;
        let state = build_widget_state(&s);
        let badges: Vec<&str> = state.entries.iter().map(|e| e.badge.as_str()).collect();
        assert_eq!(badges, vec!["5H", "S", "M"]);
        assert!(state.placeholder.is_none());
        assert_eq!(state.title.as_deref(), Some("Kodo"));

        s.settings.tray_weekly = false;
        s.settings.tray_monthly = false;
        let state = build_widget_state(&s);
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].badge, "5H");
        assert_eq!(state.entries[0].value, "31 %");

        // A full monthly window hides the short windows and shows when it resets.
        let reset = Utc::now() + chrono::Duration::days(5) + chrono::Duration::hours(3);
        let mut limited = demo_usage();
        limited.monthly.status = "rate-limited".into();
        limited.monthly.percent = 100;
        limited.monthly.resets_at = reset.to_rfc3339();
        let mut s2 = loaded_state(Some(limited), None);
        s2.settings = Settings {
            language: Language::Fr,
            ..Settings::default()
        };
        s2.error = None;
        let state = build_widget_state(&s2);
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].badge, "M");
        assert_eq!(state.entries[0].value, view::until_text(reset, Lang::Fr));
        assert_eq!(state.entries[0].severity, anytaskbar::Severity::Critical);

        // A full weekly window hides the shorter rolling window but keeps the monthly quota.
        let mut limited = demo_usage();
        limited.rolling.percent = 0;
        limited.weekly.percent = 100;
        limited.weekly.resets_at = reset.to_rfc3339();
        let mut s3 = loaded_state(Some(limited), None);
        s3.settings = Settings {
            language: Language::Fr,
            ..Settings::default()
        };
        s3.error = None;
        let state = build_widget_state(&s3);
        let badges: Vec<&str> = state.entries.iter().map(|e| e.badge.as_str()).collect();
        assert_eq!(badges, vec!["S", "M"]);
        assert_eq!(state.entries[0].value, view::until_text(reset, Lang::Fr));
        assert_eq!(state.entries[0].severity, anytaskbar::Severity::Critical);
        assert_eq!(state.entries[1].value, "63 %");
        assert_ne!(state.entries[1].severity, anytaskbar::Severity::Critical);

        // With no full window, a 0 % window stays visible.
        let mut partial = demo_usage();
        partial.rolling.percent = 0;
        let mut s4 = loaded_state(Some(partial), None);
        s4.settings = Settings {
            language: Language::Fr,
            ..Settings::default()
        };
        s4.error = None;
        let state = build_widget_state(&s4);
        let badges: Vec<&str> = state.entries.iter().map(|e| e.badge.as_str()).collect();
        assert_eq!(badges, vec!["5H", "S", "M"]);
        assert_eq!(state.entries[0].value, "0 %");

        // Error and loading states show a placeholder instead of stale numbers.
        let mut err = loaded_state(None, Some("401".into()));
        err.settings = Settings {
            language: Language::Fr,
            ..Settings::default()
        };
        assert_eq!(
            build_widget_state(&err).placeholder.as_deref(),
            Some("indisponible")
        );
        let mut loading = loaded_state(None, None);
        loading.settings = Settings {
            language: Language::Fr,
            ..Settings::default()
        };
        assert_eq!(
            build_widget_state(&loading).placeholder.as_deref(),
            Some("chargement…")
        );
        // English follows the language setting: W badge and English placeholders.
        loading.settings.language = Language::En;
        assert_eq!(
            build_widget_state(&loading).placeholder.as_deref(),
            Some("loading…")
        );
        let mut en = loaded_state(Some(demo_usage()), None);
        en.error = None;
        en.settings = Settings {
            language: Language::En,
            ..Settings::default()
        };
        let state = build_widget_state(&en);
        let badges: Vec<&str> = state.entries.iter().map(|e| e.badge.as_str()).collect();
        assert_eq!(badges, vec!["5H", "W", "M"]);
    }

    #[test]
    fn tray_menu_without_usage_shows_placeholder() {
        let menu = build_menu(None, &Settings::default(), &[], None, Lang::Fr);
        assert!(
            matches!(&menu[0], TrayItem::Action { enabled: false, label, .. } if label.contains("Aucune donnée"))
        );
        assert!(is_checked(find_item(&menu, "alerts").unwrap()));
        assert!(!is_checked(find_item(&menu, "login").unwrap()));
        assert!(is_checked(find_item(&menu, "theme:system").unwrap()));
        assert!(is_checked(find_item(&menu, "opacity:100").unwrap()));
        assert!(is_checked(find_item(&menu, "align-x:end").unwrap()));
        assert!(is_checked(find_item(&menu, "align-y:bottom").unwrap()));
    }

    #[test]
    fn moving_the_widget_updates_the_offset_and_keeps_it_on_screen() {
        let mut s = loaded_state(Some(demo_usage()), None);
        s.settings = Settings::default();
        crate::move_widget(&mut s, 48);
        assert_eq!(s.settings.widget_offset_x, 60);
        crate::move_widget(&mut s, -1000);
        assert_eq!(s.settings.widget_offset_x, 0);
        if cfg!(not(target_os = "linux")) {
            let menu = build_menu(Some(&demo_usage()), &s.settings, &[], None, Lang::Fr);
            assert!(matches!(
                find_item(&menu, "widget:left"),
                Some(TrayItem::Action { .. })
            ));
            assert!(matches!(
                find_item(&menu, "widget:right"),
                Some(TrayItem::Action { .. })
            ));
            assert!(matches!(
                find_item(&menu, "widget:reset"),
                Some(TrayItem::Action { .. })
            ));
        }
    }

    #[test]
    fn error_banner_renders_without_usage() {
        let state = loaded_state(None, Some("Clé API refusée (401)".into()));
        let mut rt = Runtime::new(state, view::view, PANEL_SIZE, Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(rt.find("refresh").is_some());
        assert!(rt.find("rolling").is_none());
    }

    #[test]
    fn countdown_formats_durations() {
        let now = Utc::now();
        assert_eq!(
            view::until_text(now + chrono::Duration::seconds(30), Lang::Fr),
            "1 min"
        );
        assert_eq!(
            view::until_text(now + chrono::Duration::seconds(3 * 3600 + 5 * 60), Lang::Fr),
            "3 h 05 min"
        );
        assert_eq!(
            view::until_text(now + chrono::Duration::seconds(2 * 86_400 + 3600), Lang::Fr),
            "2 j 1 h"
        );
        assert_eq!(
            view::until_text(now - chrono::Duration::seconds(10), Lang::Fr),
            "maintenant"
        );
    }

    #[test]
    fn alerts_fire_once_per_threshold_and_reset() {
        let settings = Settings {
            alerts_enabled: true,
            warn_at: 80,
            critical_at: 95,
            ..Settings::default()
        };
        let mut alerts = AlertState::default();
        let mut usage = demo_usage();
        usage.rolling.percent = 50;
        assert!(plan_notifications(&usage, &settings, &mut alerts, Lang::Fr).is_empty());

        usage.rolling.percent = 82;
        let first = plan_notifications(&usage, &settings, &mut alerts, Lang::Fr);
        assert_eq!(first.len(), 1);
        assert!(
            plan_notifications(&usage, &settings, &mut alerts, Lang::Fr).is_empty(),
            "no repeat"
        );

        usage.rolling.percent = 96;
        let crit = plan_notifications(&usage, &settings, &mut alerts, Lang::Fr);
        assert_eq!(crit.len(), 1);
        assert!(crit[0].1.contains("presque épuisé"));

        usage.rolling.resets_at = "2026-12-21T19:10:05.000Z".into();
        usage.rolling.percent = 82;
        assert_eq!(
            plan_notifications(&usage, &settings, &mut alerts, Lang::Fr).len(),
            1,
            "new window alerts again"
        );

        usage.rolling.percent = 10;
        assert!(plan_notifications(&usage, &settings, &mut alerts, Lang::Fr).is_empty());
        assert!(!alerts.meters.contains_key("rolling"));
    }

    #[test]
    fn severity_colors_follow_thresholds() {
        assert_eq!(Severity::for_percent(79, false, 80, 95), Severity::Ok);
        assert_eq!(Severity::for_percent(80, false, 80, 95), Severity::Warn);
        assert_eq!(Severity::for_percent(95, false, 80, 95), Severity::Critical);
    }
}
