//! Tiny two-language layer (French / English). Call sites carry both texts inline and pick one
//! with [`t`]; the language follows Windows unless the user picks one in the settings.

use serde::{Deserialize, Serialize};

use crate::icon::Window;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// Follow the system display language: French when it is French, English otherwise.
    #[default]
    Auto,
    Fr,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Fr,
}

pub fn resolve(language: Language) -> Lang {
    match language {
        Language::Fr => Lang::Fr,
        Language::En => Lang::En,
        Language::Auto => system_lang(),
    }
}

#[cfg_attr(not(windows), allow(unused_variables))]
#[allow(unsafe_code)]
pub fn system_lang() -> Lang {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
        // SAFETY: no arguments; reads the current user's UI language identifier.
        let id = unsafe { GetUserDefaultUILanguage() };
        if id & 0x3ff == 0x0c {
            Lang::Fr
        } else {
            Lang::En
        }
    }
    #[cfg(not(windows))]
    {
        let locale = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LC_MESSAGES"))
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if locale.starts_with("fr") {
            Lang::Fr
        } else {
            Lang::En
        }
    }
}

/// Picks the French or the English text.
pub fn t(lang: Lang, fr: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Fr => fr,
        Lang::En => en,
    }
}

/// Alias for [`t`], handy where a variable named `t` holds the theme.
pub fn tr(lang: Lang, fr: &'static str, en: &'static str) -> &'static str {
    t(lang, fr, en)
}

/// Short badge used on the tray icon and in the taskbar widget for a quota window.
pub fn window_badge(lang: Lang, window: Window) -> &'static str {
    match (lang, window) {
        (_, Window::Rolling) => "5H",
        (Lang::Fr, Window::Weekly) => "S",
        (Lang::En, Window::Weekly) => "W",
        (_, Window::Monthly) => "M",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_language_text() {
        assert_eq!(t(Lang::Fr, "Réglages", "Settings"), "Réglages");
        assert_eq!(t(Lang::En, "Réglages", "Settings"), "Settings");
        assert_eq!(resolve(Language::Fr), Lang::Fr);
        assert_eq!(resolve(Language::En), Lang::En);
        assert!(matches!(resolve(Language::Auto), Lang::Fr | Lang::En));
    }

    #[test]
    fn weekly_badge_follows_the_language() {
        assert_eq!(window_badge(Lang::Fr, Window::Weekly), "S");
        assert_eq!(window_badge(Lang::En, Window::Weekly), "W");
        assert_eq!(window_badge(Lang::Fr, Window::Rolling), "5H");
        assert_eq!(window_badge(Lang::En, Window::Monthly), "M");
    }
}
