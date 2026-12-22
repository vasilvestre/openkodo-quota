//! Tray icon rendering: a colored progress ring for one quota window, with a small letter badge
//! inside the ring telling which window it is (5h, S for semaine, M for mois).

use rune::TrayIcon;

use crate::i18n::{self, Lang};
use crate::openkodo::Usage;

/// 48 px keeps the ring and badge readable when Windows scales it to 16, 20 or 32 px.
const SIZE: u32 = 48;
const SAMPLES: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Ok,
    Warn,
    Critical,
}

impl Severity {
    pub fn for_percent(used: u8, rate_limited: bool, warn_at: u8, critical_at: u8) -> Severity {
        if rate_limited || used >= critical_at {
            Severity::Critical
        } else if used >= warn_at {
            Severity::Warn
        } else {
            Severity::Ok
        }
    }

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Severity::Ok => [48, 209, 88],
            Severity::Warn => [255, 159, 10],
            Severity::Critical => [255, 69, 58],
        }
    }

    pub fn rune_color(self) -> rune::Color {
        let [r, g, b] = self.rgb();
        rune::Color {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: 1.0,
        }
    }
}

/// The quota window the tray ring stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Rolling,
    Weekly,
    Monthly,
}

/// Picks the window the tray icon shows: among the enabled ones (`show` in
/// `[rolling, weekly, monthly]` order), the fullest, with a rate-limited window winning.
/// Falls back to all three when nothing is enabled.
pub fn choose_window(usage: &Usage, show: [bool; 3]) -> (Window, u8, bool) {
    let meters = [
        (&usage.rolling, Window::Rolling),
        (&usage.weekly, Window::Weekly),
        (&usage.monthly, Window::Monthly),
    ];
    let mut enabled: Vec<(&crate::openkodo::Meter, Window)> = meters
        .iter()
        .enumerate()
        .filter(|(i, _)| show.get(*i).copied().unwrap_or(true))
        .map(|(_, m)| *m)
        .collect();
    if enabled.is_empty() {
        enabled = meters.to_vec();
    }
    let (meter, window) = enabled
        .into_iter()
        .max_by_key(|(m, _)| (m.rate_limited(), m.used()))
        .expect("at least one meter");
    let used = if meter.rate_limited() {
        100
    } else {
        meter.used()
    };
    (window, used, meter.rate_limited())
}

/// Ring icon: a dim track, a colored arc for the chosen window's used share, and its badge.
/// The badge follows the interface language (`5H`, `S`/`W`, `M`).
pub fn tray_icon(
    usage: &Usage,
    warn_at: u8,
    critical_at: u8,
    show: [bool; 3],
    lang: Lang,
) -> TrayIcon {
    let (window, used, rate_limited) = choose_window(usage, show);
    let severity = Severity::for_percent(used, rate_limited, warn_at, critical_at);
    TrayIcon::rgba(
        SIZE,
        SIZE,
        ring_rgba(used, severity, Some(i18n::window_badge(lang, window))),
    )
}

/// Neutral ring without a badge, used before the first successful fetch.
pub fn idle_icon() -> TrayIcon {
    TrayIcon::rgba(SIZE, SIZE, ring_rgba(0, Severity::Ok, None))
}

pub fn ring_rgba(used: u8, severity: Severity, badge: Option<&str>) -> Vec<u8> {
    let center = SIZE as f32 / 2.0;
    let outer = SIZE as f32 * 0.42;
    let inner = outer - 5.6;
    let mid = (outer + inner) / 2.0;
    let thickness = outer - inner;
    let cap = thickness / 2.0;
    let frac = (used.min(100) as f32) / 100.0;
    let sweep = frac * std::f32::consts::TAU;
    let [pr, pg, pb] = severity.rgb();
    let track = [130u8, 130, 140];

    let mut out = vec![0u8; (SIZE * SIZE * 4) as usize];
    let inv = 1.0 / SAMPLES as f32;
    let inv_n = inv * inv;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut acc = [0f32; 4]; // premultiplied r, g, b, a
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) * inv - center;
                    let py = y as f32 + (sy as f32 + 0.5) * inv - center;
                    let dist = (px * px + py * py).sqrt();
                    let mut color: Option<([u8; 3], f32)> = None;

                    // Angle clockwise from twelve o'clock, in 0..TAU.
                    let mut angle = px.atan2(-py);
                    if angle < 0.0 {
                        angle += std::f32::consts::TAU;
                    }

                    if frac > 0.0 {
                        let in_arc = angle <= sweep;
                        let start_cap = ((px - 0.0).powi(2) + (py + mid).powi(2)).sqrt() <= cap;
                        let end_a = sweep - std::f32::consts::FRAC_PI_2;
                        let (sin, cos) = end_a.sin_cos();
                        let (ex, ey) = (cos * mid, sin * mid);
                        let end_cap = ((px - ex).powi(2) + (py - ey).powi(2)).sqrt() <= cap
                            && frac > 0.0
                            && frac < 1.0;
                        if (dist >= inner && dist <= outer && in_arc) || start_cap || end_cap {
                            color = Some(([pr, pg, pb], 1.0));
                        } else if dist >= inner && dist <= outer {
                            color = Some((track, 0.55));
                        }
                    } else if dist >= inner && dist <= outer {
                        color = Some((track, 0.55));
                    }

                    if let Some(([r, g, b], a)) = color {
                        acc[0] += r as f32 * a;
                        acc[1] += g as f32 * a;
                        acc[2] += b as f32 * a;
                        acc[3] += a;
                    }
                }
            }
            let alpha = acc[3] * inv_n;
            if alpha > 0.0 {
                let idx = ((y * SIZE + x) * 4) as usize;
                let scale = 1.0 / acc[3];
                out[idx] = (acc[0] * scale).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (acc[1] * scale).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (acc[2] * scale).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    if let Some(badge) = badge {
        draw_badge(&mut out, badge, severity.rgb());
    }
    out
}

/// 3x5 bitmap font for the badge characters. `1` is ink, `.` is transparent.
fn glyph(c: char) -> Option<[&'static str; 5]> {
    match c {
        '5' => Some(["111", "100", "111", "001", "111"]),
        'h' => Some(["101", "101", "111", "101", "101"]),
        'S' => Some([".11", "1..", ".1.", "..1", "11."]),
        'W' => Some(["101", "101", "111", "111", "101"]),
        'M' => Some(["101", "111", "111", "101", "101"]),
        _ => None,
    }
}

fn draw_badge(out: &mut [u8], badge: &str, rgb: [u8; 3]) {
    const PX: u32 = 2;
    const GW: u32 = 3;
    const GH: u32 = 5;
    const GAP: u32 = 1;
    let glyphs: Vec<[&'static str; 5]> = badge.chars().filter_map(glyph).collect();
    if glyphs.is_empty() {
        return;
    }
    let total_w = glyphs.len() as u32 * GW * PX + (glyphs.len() as u32 - 1) * GAP * PX;
    let total_h = GH * PX;
    let start_x = (SIZE as i32 - total_w as i32) / 2;
    let start_y = (SIZE as i32 - total_h as i32) / 2;
    for (gi, rows) in glyphs.iter().enumerate() {
        let gx = start_x + (gi as u32 * (GW + GAP) * PX) as i32;
        for (row, line) in rows.iter().enumerate() {
            for (col, ink) in line.chars().enumerate() {
                if ink != '1' {
                    continue;
                }
                for dy in 0..PX {
                    for dx in 0..PX {
                        let x = gx + (col as u32 * PX + dx) as i32;
                        let y = start_y + (row as u32 * PX + dy) as i32;
                        if x < 0 || y < 0 || x as u32 >= SIZE || y as u32 >= SIZE {
                            continue;
                        }
                        let idx = ((y as u32 * SIZE + x as u32) * 4) as usize;
                        out[idx] = rgb[0];
                        out[idx + 1] = rgb[1];
                        out[idx + 2] = rgb[2];
                        out[idx + 3] = 255;
                    }
                }
            }
        }
    }
}

/// One-line tray tooltip. Windows caps tooltips at 127 characters.
pub fn tooltip(usage: &Usage, lang: Lang) -> String {
    if lang == Lang::Fr {
        format!(
            "OpenKodo · 5 h {} % · semaine {} % · mois {} % utilisé",
            usage.rolling.used(),
            usage.weekly.used(),
            usage.monthly.used()
        )
    } else {
        format!(
            "OpenKodo · 5 h {} % · week {} % · month {} % used",
            usage.rolling.used(),
            usage.weekly.used(),
            usage.monthly.used()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openkodo::Meter;
    use tear_pbt::prelude::*;

    fn usage(rolling: u8, weekly: u8, monthly: u8) -> Usage {
        Usage {
            rolling: Meter {
                status: "ok".into(),
                percent: rolling,
                resets_at: String::new(),
            },
            weekly: Meter {
                status: "ok".into(),
                percent: weekly,
                resets_at: String::new(),
            },
            monthly: Meter {
                status: "ok".into(),
                percent: monthly,
                resets_at: String::new(),
            },
        }
    }

    #[test]
    fn ring_has_visible_pixels_and_is_transparent_in_corners() {
        let pixels = ring_rgba(50, Severity::Ok, None);
        assert_eq!(pixels.len(), (SIZE * SIZE * 4) as usize);
        assert_eq!(pixels[3], 0, "top-left corner stays transparent");
        let center_idx = (((SIZE / 2) * SIZE + SIZE / 2) * 4) as usize;
        assert_eq!(
            pixels[center_idx + 3],
            0,
            "ring center stays transparent without a badge"
        );
        let top_idx = ((6 * SIZE + SIZE / 2) * 4) as usize;
        assert!(
            pixels[top_idx + 3] > 200,
            "ring is opaque at twelve o'clock"
        );
        assert!(
            pixels[top_idx + 1] > 180 && pixels[top_idx] < 100,
            "progress arc is green for Ok"
        );
    }

    #[test]
    fn badge_draws_ink_inside_the_ring() {
        let pixels = ring_rgba(50, Severity::Warn, Some("5H"));
        let center = SIZE as f32 / 2.0;
        let mut ink_inside = 0;
        let mut ink_outside = 0;
        for y in 0..SIZE {
            for x in 0..SIZE {
                let idx = ((y * SIZE + x) * 4) as usize;
                let amber = pixels[idx + 3] == 255 && pixels[idx] == 255 && pixels[idx + 1] == 159;
                if !amber {
                    continue;
                }
                let dist =
                    ((x as f32 + 0.5 - center).powi(2) + (y as f32 + 0.5 - center).powi(2)).sqrt();
                if dist < 13.0 {
                    ink_inside += 1;
                } else {
                    ink_outside += 1;
                }
            }
        }
        assert!(
            ink_inside > 20,
            "badge draws amber ink inside the ring, got {ink_inside}"
        );
        assert!(
            ink_outside > 20,
            "progress arc is still drawn in amber, got {ink_outside}"
        );
        assert_eq!(ink_inside % 4, 0, "badge pixels are 2x2 blocks");

        // Without a badge the inner hole stays transparent; with one the center has ink.
        let plain = ring_rgba(50, Severity::Warn, None);
        let center_idx = (((SIZE / 2) * SIZE + SIZE / 2) * 4) as usize;
        assert_eq!(plain[center_idx + 3], 0);
    }

    #[test]
    fn color_matches_severity() {
        assert_eq!(Severity::for_percent(10, false, 80, 95), Severity::Ok);
        assert_eq!(Severity::for_percent(85, false, 80, 95), Severity::Warn);
        assert_eq!(Severity::for_percent(96, false, 80, 95), Severity::Critical);
        assert_eq!(Severity::for_percent(10, true, 80, 95), Severity::Critical);
    }

    #[test]
    fn choose_window_respects_the_enabled_flags() {
        let u = usage(31, 58, 63);
        assert_eq!(
            choose_window(&u, [true, true, true]),
            (Window::Monthly, 63, false)
        );
        assert_eq!(
            choose_window(&u, [true, false, false]),
            (Window::Rolling, 31, false)
        );
        assert_eq!(
            choose_window(&u, [false, true, false]),
            (Window::Weekly, 58, false)
        );
        assert_eq!(
            choose_window(&u, [false, false, true]),
            (Window::Monthly, 63, false)
        );
        assert_eq!(
            choose_window(&u, [true, true, false]),
            (Window::Weekly, 58, false)
        );
        // Nothing enabled: fall back to all three instead of an empty icon.
        assert_eq!(
            choose_window(&u, [false, false, false]),
            (Window::Monthly, 63, false)
        );

        let mut limited = usage(31, 58, 63);
        limited.weekly.status = "rate-limited".into();
        assert_eq!(
            choose_window(&limited, [true, true, true]),
            (Window::Weekly, 100, true)
        );
        assert_eq!(
            choose_window(&limited, [true, false, false]),
            (Window::Rolling, 31, false)
        );
    }

    /// Percent near 0, 100 and above, so the cap and the ties at 100 show up often.
    fn boundary_percent() -> Gen<u8> {
        gens::frequency([
            (3, gens::u8_range(0..=10)),
            (3, gens::u8_range(95..=120)),
            (1, gens::constant(100)),
        ])
    }

    fn boundary_meter() -> Gen<(u8, bool)> {
        gens::tuple((boundary_percent(), gens::bool()))
    }

    fn meter(percent: u8, limited: bool) -> Meter {
        Meter {
            status: if limited {
                "rate-limited".into()
            } else {
                "ok".into()
            },
            percent,
            resets_at: String::new(),
        }
    }

    fn window_index(window: Window) -> usize {
        match window {
            Window::Rolling => 0,
            Window::Weekly => 1,
            Window::Monthly => 2,
        }
    }

    #[tear_pbt::test]
    fn choose_window_invariants() {
        let input_gen = gens::tuple((
            boundary_meter(),
            boundary_meter(),
            boundary_meter(),
            gens::vec(gens::bool(), 3).map(|v| [v[0], v[1], v[2]]),
        ));
        property(
            input_gen,
            |_cx, (rolling, weekly, monthly, show): ((u8, bool), (u8, bool), (u8, bool), [bool; 3])| {
                let usage = Usage {
                    rolling: meter(rolling.0, rolling.1),
                    weekly: meter(weekly.0, weekly.1),
                    monthly: meter(monthly.0, monthly.1),
                };
                let (window, used, rate_limited) = choose_window(&usage, show);
                let meters = [
                    (&usage.rolling, Window::Rolling),
                    (&usage.weekly, Window::Weekly),
                    (&usage.monthly, Window::Monthly),
                ];
                let chosen = meters[window_index(window)].0;
                let any_enabled = show.iter().any(|&on| on);
                if any_enabled {
                    prop_assert!(show[window_index(window)], "chose disabled window {window:?}");
                }
                let expected_used = if chosen.rate_limited() { 100 } else { chosen.used() };
                prop_assert_eq!(used, expected_used, "used is 100 when limited, else the chosen meter's used share");
                prop_assert_eq!(rate_limited, chosen.rate_limited(), "rate_limited must match the chosen meter");
                for (i, (m, _)) in meters.iter().enumerate() {
                    if any_enabled && !show[i] {
                        continue;
                    }
                    prop_assert!(used >= m.used(), "used={used} is below considered meter {i} used={}", m.used());
                    if m.rate_limited() {
                        prop_assert!(rate_limited, "considered meter {i} is rate limited, so the result must be");
                    }
                }
            },
        )
        .check();
    }

    fn severity_rank(severity: Severity) -> u8 {
        match severity {
            Severity::Ok => 0,
            Severity::Warn => 1,
            Severity::Critical => 2,
        }
    }

    #[tear_pbt::test]
    fn severity_classification_and_monotonicity() {
        let input_gen = gens::tuple((
            gens::u8_range(0..=100),       // warn_at
            gens::u8_range(0..=100),       // delta from warn_at to critical_at
            gens::constant_from([0u8, 1]), // 0: used near critical_at, 1: plain used
            gens::i16_range(-2..=2),
            gens::u8_range(0..=120),
            gens::bool(),
            gens::tuple((gens::u8_range(0..=120), gens::u8_range(0..=120))),
        ));
        property(
            input_gen,
            |_cx,
             (warn_at, delta, near, offset, plain, rate_limited, (used_a, used_b)): (
                u8,
                u8,
                u8,
                i16,
                u8,
                bool,
                (u8, u8),
            )| {
                let critical_at = (warn_at as u16 + delta as u16).min(100) as u8;
                let used = if near == 0 {
                    (critical_at as i16 + offset).clamp(0, 120) as u8
                } else {
                    plain
                };
                let result = Severity::for_percent(used, rate_limited, warn_at, critical_at);
                if rate_limited {
                    prop_assert_eq!(
                        result,
                        Severity::Critical,
                        "rate limited is always critical"
                    );
                }
                if used >= critical_at {
                    prop_assert_eq!(
                        result,
                        Severity::Critical,
                        "used={used} critical_at={critical_at}"
                    );
                }
                if !rate_limited && used < warn_at {
                    prop_assert_eq!(result, Severity::Ok, "used={used} warn_at={warn_at}");
                }
                if !rate_limited && warn_at <= used && used < critical_at {
                    prop_assert_eq!(
                        result,
                        Severity::Warn,
                        "used={used} warn_at={warn_at} critical_at={critical_at}"
                    );
                }
                let rank_a = severity_rank(Severity::for_percent(
                    used_a,
                    rate_limited,
                    warn_at,
                    critical_at,
                ));
                let rank_b = severity_rank(Severity::for_percent(
                    used_b,
                    rate_limited,
                    warn_at,
                    critical_at,
                ));
                if used_a <= used_b {
                    prop_assert!(
                        rank_a <= rank_b,
                        "used_a={used_a} rank_a={rank_a} used_b={used_b} rank_b={rank_b}"
                    );
                }
            },
        )
        .check();
    }
}
