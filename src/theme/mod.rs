// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 ntrospect0
// Copyright (C) 2026 nicococo

use ratatui::style::{Color, Modifier, Style};

pub const PRESETS: [&str; 6] = ["arcade", "docket", "afterburn", "lagoon", "paper", "notes"];

#[derive(Debug, Clone)]
pub struct Theme {
    pub notes_background: Option<Color>,
    pub border_focused: Style,
    pub border_unfocused: Style,
    pub widget_title_focused: Style,
    pub widget_title_unfocused: Style,
    pub metadata_focused: Style,
    pub metadata_unfocused: Style,
    pub text_plain: Style,
    pub text_brilliant: Style,
    pub text_dim: Style,
    pub text_selected: Style,
    pub text_focused: Style,
    pub text_shortcut: Style,
}

impl Default for Theme {
    fn default() -> Self {
        Self::builtin_defaults()
    }
}

impl Theme {
    pub fn from_name(name: &str) -> Self {
        if let Some(colors) = name.strip_prefix("custom:") {
            let parsed: Option<Vec<_>> = colors.split(',').map(parse_hex_color).collect();
            if let Some(parsed) = parsed.filter(|parsed| parsed.len() == 5) {
                let fg = if luminance(parsed[0]) > 0.5 {
                    rgb(18, 18, 28)
                } else {
                    rgb(250, 248, 244)
                };
                return Self::from_colors(
                    parsed[0], fg, parsed[1], parsed[2], parsed[3], parsed[4], true,
                );
            }
        }
        match name {
            "afterburn" => Self::from_colors(
                rgb(12, 9, 23),
                rgb(255, 245, 230),
                rgb(255, 92, 62),
                rgb(255, 45, 165),
                rgb(59, 220, 255),
                rgb(191, 255, 76),
                true,
            ),
            "lagoon" => Self::from_colors(
                rgb(7, 25, 32),
                rgb(235, 255, 249),
                rgb(255, 108, 92),
                rgb(88, 238, 215),
                rgb(192, 137, 255),
                rgb(255, 220, 89),
                true,
            ),
            "paper" => Self::from_colors(
                rgb(24, 22, 26),
                rgb(255, 246, 226),
                rgb(228, 103, 68),
                rgb(89, 204, 191),
                rgb(190, 153, 230),
                rgb(238, 193, 91),
                false,
            ),
            "arcade" => Self::from_colors(
                rgb(15, 13, 43),
                rgb(245, 242, 255),
                rgb(255, 88, 181),
                rgb(104, 235, 255),
                rgb(186, 255, 75),
                rgb(255, 184, 66),
                true,
            ),
            "notes" => {
                let mut theme = Self::from_colors(
                    rgb(16, 18, 28),
                    rgb(239, 237, 255),
                    rgb(255, 112, 74),
                    rgb(255, 103, 182),
                    rgb(89, 231, 255),
                    rgb(190, 255, 116),
                    false,
                );
                theme.notes_background = Some(rgb(31, 39, 55));
                theme
            }
            _ => Self::from_colors(
                rgb(16, 18, 28),
                rgb(239, 237, 255),
                rgb(255, 112, 74),
                rgb(255, 103, 182),
                rgb(89, 231, 255),
                rgb(190, 255, 116),
                false,
            ),
        }
    }

    pub fn random_name() -> String {
        let mut bytes = [0u8; 5];
        if getrandom::getrandom(&mut bytes).is_err() {
            let seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = (seed >> (i * 8)) as u8;
            }
        }
        let light = bytes[0] % 5 == 0;
        let bg = if light {
            let base = 236 + bytes[1] % 16;
            rgb(
                base,
                base.saturating_sub(bytes[2] % 8),
                base.saturating_sub(bytes[3] % 18),
            )
        } else {
            rgb(bytes[1] % 24, bytes[2] % 22, bytes[3] % 32)
        };
        let accents = [
            high_contrast_hue(bytes[1], bg, light),
            high_contrast_hue(bytes[2], bg, light),
            high_contrast_hue(bytes[3], bg, light),
            high_contrast_hue(bytes[4], bg, light),
        ];
        format!(
            "custom:{},{},{},{},{}",
            color_hex(bg),
            color_hex(accents[0]),
            color_hex(accents[1]),
            color_hex(accents[2]),
            color_hex(accents[3])
        )
    }

    pub fn check(&self) -> Vec<String> {
        let bg = self.text_plain.bg.unwrap_or(rgb(16, 18, 28));
        let roles = [
            (
                "body text",
                self.text_plain.fg.unwrap_or(rgb(239, 237, 255)),
                4.5,
            ),
            (
                "dim text",
                self.text_dim.fg.unwrap_or(rgb(150, 150, 160)),
                3.0,
            ),
            (
                "highlight text",
                self.text_brilliant.fg.unwrap_or(rgb(255, 255, 255)),
                4.5,
            ),
            (
                "selected text",
                self.text_selected.fg.unwrap_or(rgb(255, 255, 255)),
                4.5,
            ),
            (
                "focused text",
                self.text_focused.fg.unwrap_or(rgb(255, 255, 255)),
                4.5,
            ),
            (
                "shortcut text",
                self.text_shortcut.fg.unwrap_or(rgb(255, 255, 255)),
                4.5,
            ),
            (
                "focused title",
                self.widget_title_focused.fg.unwrap_or(rgb(0, 0, 0)),
                4.5,
            ),
            (
                "focused border",
                self.border_focused.fg.unwrap_or(rgb(255, 255, 255)),
                3.0,
            ),
            (
                "metadata",
                self.metadata_focused.fg.unwrap_or(rgb(255, 255, 255)),
                3.0,
            ),
        ];
        let mut issues = Vec::new();
        for (name, fg, minimum) in roles {
            let against = if name == "focused title" {
                self.widget_title_focused.bg.unwrap_or(bg)
            } else {
                self.text_plain.bg.unwrap_or(bg)
            };
            let ratio = contrast_ratio(fg, against);
            if fg == against || ratio < minimum {
                issues.push(format!(
                    "{name} contrast is {ratio:.1}:1 (aim for {minimum:.1}:1)"
                ));
            }
        }
        if let Some(notes_bg) = self.notes_background {
            let ratio = contrast_ratio(self.text_plain.fg.unwrap_or(rgb(239, 237, 255)), notes_bg);
            if ratio < 4.5 {
                issues.push(format!(
                    "notes background contrast is {ratio:.1}:1 (aim for 4.5:1)"
                ));
            }
        }
        let selection_bg = self.text_selected.fg.unwrap_or(Color::Yellow);
        let selection_ratio = contrast_ratio(self.foreground_on(selection_bg), selection_bg);
        if selection_ratio < 4.5 {
            issues.push(format!(
                "selection contrast is {selection_ratio:.1}:1 (aim for 4.5:1)"
            ));
        }
        if issues.is_empty() {
            if self.text_plain.bg.is_none() {
                issues.push("Readable against a dark-terminal assumption; the terminal background is inherited.".into());
            } else {
                issues.push("Readable: text/background separation passes.".into());
            }
        }
        issues
    }

    fn from_colors(
        bg: Color,
        fg: Color,
        a1: Color,
        a2: Color,
        a3: Color,
        a4: Color,
        paint_bg: bool,
    ) -> Self {
        let near_black = Color::Black;
        let near_white = rgb(255, 255, 255);
        let title_fg = if contrast_ratio(near_black, a1) > contrast_ratio(near_white, a1) {
            near_black
        } else {
            near_white
        };
        let faded = blend(fg, bg, 0.70);
        Self {
            notes_background: None,
            border_focused: Style::default().fg(a1).add_modifier(Modifier::BOLD),
            border_unfocused: Style::default().fg(blend(a2, bg, 0.45)),
            widget_title_focused: Style::default()
                .fg(title_fg)
                .bg(a1)
                .add_modifier(Modifier::BOLD),
            widget_title_unfocused: Style::default().fg(a2).add_modifier(Modifier::BOLD),
            metadata_focused: Style::default().fg(a4),
            metadata_unfocused: Style::default().fg(faded).add_modifier(Modifier::DIM),
            text_plain: {
                let mut style = Style::default().fg(fg);
                if paint_bg {
                    style = style.bg(bg);
                }
                style
            },
            text_brilliant: Style::default().fg(a2).add_modifier(Modifier::BOLD),
            text_dim: Style::default().fg(faded),
            text_selected: Style::default().fg(a4).add_modifier(Modifier::BOLD),
            text_focused: Style::default().fg(a3).add_modifier(Modifier::BOLD),
            text_shortcut: Style::default().fg(a1).add_modifier(Modifier::BOLD),
        }
    }

    /// High-contrast fallback palette shared by panes and app chrome.
    pub fn builtin_defaults() -> Self {
        Self::from_name("arcade")
    }

    /// Helper used by widget borders: picks `border_focused` when the cell
    /// is currently focused, `border_unfocused` otherwise.
    pub fn border_style(&self, focused: bool) -> Style {
        if focused {
            self.border_focused
        } else {
            self.border_unfocused
        }
    }

    /// Focused/unfocused pair for the title text on the border.
    pub fn widget_title_style(&self, focused: bool) -> Style {
        if focused {
            self.widget_title_focused
        } else {
            self.widget_title_unfocused
        }
    }

    /// Focused/unfocused pair for the right-aligned metadata suffix.
    pub fn metadata_style(&self, focused: bool) -> Style {
        if focused {
            self.metadata_focused
        } else {
            self.metadata_unfocused
        }
    }

    pub fn foreground_on(&self, background: Color) -> Color {
        let black = Color::Black;
        let white = rgb(255, 255, 255);
        if contrast_ratio(black, background) > contrast_ratio(white, background) {
            black
        } else {
            white
        }
    }

    pub fn selected_row_style(&self) -> Style {
        let bg = self.text_selected.fg.unwrap_or(Color::Yellow);
        Style::default()
            .fg(self.foreground_on(bg))
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    }
}

fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

fn color_hex(color: Color) -> String {
    if let Color::Rgb(r, g, b) = color {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        "#000000".into()
    }
}

fn high_contrast_hue(hue: u8, bg: Color, light: bool) -> Color {
    let value = if light { 43.0 } else { 93.0 };
    for saturation in [88.0, 72.0, 56.0, 40.0, 24.0, 8.0, 0.0] {
        let color = hue_color(hue, value, saturation);
        if contrast_ratio(color, bg) >= 4.5 {
            return color;
        }
    }
    hue_color(hue, if light { 35.0 } else { 100.0 }, 0.0)
}

fn hue_color(hue: u8, value: f64, saturation: f64) -> Color {
    let h = f64::from(hue) * 360.0 / 256.0;
    let value = value / 100.0;
    let c = value * saturation / 100.0;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u16 / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = value - c;
    rgb(
        ((r + m) * 255.0) as u8,
        ((g + m) * 255.0) as u8,
        ((b + m) * 255.0) as u8,
    )
}

fn blend(a: Color, b: Color, amount: f64) -> Color {
    let (ar, ag, ab) = color_components(a);
    let (br, bg, bb) = color_components(b);
    rgb(
        (ar * amount + br * (1.0 - amount)) as u8,
        (ag * amount + bg * (1.0 - amount)) as u8,
        (ab * amount + bb * (1.0 - amount)) as u8,
    )
}

fn luminance(color: Color) -> f64 {
    let (r, g, b) = color_components(color);
    fn linear(v: f64) -> f64 {
        let v = v / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn contrast_ratio(a: Color, b: Color) -> f64 {
    let (light, dark) = {
        let a = luminance(a);
        let b = luminance(b);
        if a > b {
            (a, b)
        } else {
            (b, a)
        }
    };
    (light + 0.05) / (dark + 0.05)
}

fn color_components(color: Color) -> (f64, f64, f64) {
    match color {
        Color::Rgb(r, g, b) => (f64::from(r), f64::from(g), f64::from(b)),
        Color::Black => (0.0, 0.0, 0.0),
        Color::White => (255.0, 255.0, 255.0),
        Color::Red => (128.0, 0.0, 0.0),
        Color::Green => (0.0, 128.0, 0.0),
        Color::Yellow => (128.0, 128.0, 0.0),
        Color::Blue => (0.0, 0.0, 128.0),
        Color::Magenta => (128.0, 0.0, 128.0),
        Color::Cyan => (0.0, 128.0, 128.0),
        Color::Gray => (192.0, 192.0, 192.0),
        Color::DarkGray => (128.0, 128.0, 128.0),
        _ => (230.0, 230.0, 230.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_palettes_pass_readability_checks() {
        for name in PRESETS {
            let report = Theme::from_name(name).check();
            assert!(
                report.iter().all(|line| !line.contains("contrast")),
                "{name} failed theme check: {report:?}"
            );
        }
    }

    #[test]
    fn generated_palettes_pass_readability_checks() {
        for _ in 0..20 {
            let name = Theme::random_name();
            assert!(name.starts_with("custom:"));
            let report = Theme::from_name(&name).check();
            assert!(
                report.iter().all(|line| !line.contains("contrast")),
                "generated palette {name} failed theme check: {report:?}"
            );
        }
    }

    #[test]
    fn selected_row_foreground_contrasts_with_highlight_background() {
        for name in PRESETS {
            let theme = Theme::from_name(name);
            let style = theme.selected_row_style();
            let fg = style.fg.unwrap();
            let bg = style.bg.unwrap();
            assert!(
                contrast_ratio(fg, bg) >= 4.5,
                "{name} selection is unreadable"
            );
        }
    }
}

pub(crate) fn parse_color(s: &str) -> Option<Color> {
    let norm = s.trim().to_ascii_lowercase().replace('-', "_");
    if norm.is_empty() || norm == "default" || norm == "reset" || norm == "none" {
        return None;
    }
    if let Some(c) = parse_hex_color(&norm) {
        return Some(c);
    }
    Some(match norm.as_str() {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" | "purple" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::White,
        "gray" | "grey" => Color::Gray,
        "dark_gray" | "dark_grey" => Color::DarkGray,
        "light_red" | "bright_red" => Color::LightRed,
        "light_green" | "bright_green" => Color::LightGreen,
        "light_yellow" | "bright_yellow" => Color::LightYellow,
        "light_blue" | "bright_blue" => Color::LightBlue,
        "light_magenta" | "bright_magenta" | "light_purple" => Color::LightMagenta,
        "light_cyan" | "bright_cyan" => Color::LightCyan,
        _ => {
            tracing::warn!(color = %s, "unknown color name, treating as inherit");
            return None;
        }
    })
}

fn parse_hex_color(s: &str) -> Option<Color> {
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}
