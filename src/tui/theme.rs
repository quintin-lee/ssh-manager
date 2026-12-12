use crate::t;
use crate::error::AppError;
use ratatui::style::Color;
use std::fs;
use std::path::{Path, PathBuf};

pub const THEME_NAMES: [&str; 12] = [
    "dark",
    "light",
    "ocean",
    "sunset",
    "forest",
    "monokai",
    "nord",
    "dracula",
    "gruvbox",
    "tokyo-night",
    "catppuccin",
    "ayu",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemePalette {
    pub name: &'static str,
    pub label: String,
    pub bg: Color,
    pub surface: Color,
    pub border: Color,
    pub muted: Color,
    pub badge_bg: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    pub blue: Color,
    pub magenta: Color,
    pub cyan: Color,
    pub white: Color,
    pub bold: Color,
    pub sel_bg: Color,
    pub del_bg: Color,
    pub accent: Color,
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

impl ThemePalette {
    pub fn by_name(name: &str) -> Option<Self> {
        let static_name = THEME_NAMES.iter().copied().find(|&n| n == name)?;
        let palette = match name {
            "dark" => Self {
                name: static_name,
                label: t!("tui.theme_dark"),
                bg: rgb(0x0F1117),
                surface: rgb(0x161922),
                border: rgb(0x2D3343),
                muted: rgb(0x7B849B),
                badge_bg: rgb(0x222736),
                red: rgb(0xF87171),
                green: rgb(0x4ADE80),
                yellow: rgb(0xFACC15),
                blue: rgb(0x60A5FA),
                magenta: rgb(0xC084FC),
                cyan: rgb(0x22D3EE),
                white: rgb(0xCBD5E1),
                bold: rgb(0xF8FAFC),
                sel_bg: rgb(0x232B3E),
                del_bg: rgb(0x451A23),
                accent: rgb(0x38BDF8),
            },
            "light" => Self {
                name: static_name,
                label: t!("tui.theme_light"),
                bg: rgb(0xF8FAFC),
                surface: rgb(0xEEF2F7),
                border: rgb(0xCBD5E1),
                muted: rgb(0x64748B),
                badge_bg: rgb(0xE2E8F0),
                red: rgb(0xDC2626),
                green: rgb(0x16A34A),
                yellow: rgb(0xD97706),
                blue: rgb(0x2563EB),
                magenta: rgb(0x9333EA),
                cyan: rgb(0x0891B2),
                white: rgb(0x1E293B),
                bold: rgb(0x0F172A),
                sel_bg: rgb(0xDBEAFE),
                del_bg: rgb(0xFEE2E2),
                accent: rgb(0x2563EB),
            },
            "ocean" => Self {
                name: static_name,
                label: t!("tui.theme_ocean"),
                bg: rgb(0x0A1525),
                surface: rgb(0x0F2038),
                border: rgb(0x1E3A5F),
                muted: rgb(0x6C8EB5),
                badge_bg: rgb(0x162D4D),
                red: rgb(0xFB7185),
                green: rgb(0x34D399),
                yellow: rgb(0xFBBF24),
                blue: rgb(0x38BDF8),
                magenta: rgb(0x818CF8),
                cyan: rgb(0x2DD4BF),
                white: rgb(0xD8E6F3),
                bold: rgb(0xF0F9FF),
                sel_bg: rgb(0x193860),
                del_bg: rgb(0x4A1B2D),
                accent: rgb(0x38BDF8),
            },
            "sunset" => Self {
                name: static_name,
                label: t!("tui.theme_sunset"),
                bg: rgb(0x1A1116),
                surface: rgb(0x24171F),
                border: rgb(0x4A2B3A),
                muted: rgb(0x9E7586),
                badge_bg: rgb(0x34202B),
                red: rgb(0xFB7185),
                green: rgb(0xA3E635),
                yellow: rgb(0xFBBF24),
                blue: rgb(0xFB923C),
                magenta: rgb(0xE879F9),
                cyan: rgb(0xFDBA74),
                white: rgb(0xF5DDE3),
                bold: rgb(0xFFF1F2),
                sel_bg: rgb(0x402330),
                del_bg: rgb(0x5B1928),
                accent: rgb(0xFB923C),
            },
            "forest" => Self {
                name: static_name,
                label: t!("tui.theme_forest"),
                bg: rgb(0x0E1913),
                surface: rgb(0x14241B),
                border: rgb(0x254231),
                muted: rgb(0x6D917A),
                badge_bg: rgb(0x1C3326),
                red: rgb(0xF87171),
                green: rgb(0x4ADE80),
                yellow: rgb(0xEAB308),
                blue: rgb(0x34D399),
                magenta: rgb(0xA78BFA),
                cyan: rgb(0x2DD4BF),
                white: rgb(0xD8F3E0),
                bold: rgb(0xF0FDF4),
                sel_bg: rgb(0x203A2B),
                del_bg: rgb(0x4A1D24),
                accent: rgb(0x4ADE80),
            },
            "monokai" => Self {
                name: static_name,
                label: "Monokai".to_string(),
                bg: rgb(0x272822),
                surface: rgb(0x2E2F29),
                border: rgb(0x49483E),
                muted: rgb(0x8F908A),
                badge_bg: rgb(0x383830),
                red: rgb(0xF92672),
                green: rgb(0xA6E22E),
                yellow: rgb(0xE6DB74),
                blue: rgb(0x66D9EF),
                magenta: rgb(0xAE81FF),
                cyan: rgb(0x66D9EF),
                white: rgb(0xF8F8F2),
                bold: rgb(0xFFFFFF),
                sel_bg: rgb(0x3E3D32),
                del_bg: rgb(0x542234),
                accent: rgb(0xA6E22E),
            },
            "nord" => Self {
                name: static_name,
                label: "Nord".to_string(),
                bg: rgb(0x2E3440),
                surface: rgb(0x3B4252),
                border: rgb(0x4C566A),
                muted: rgb(0x818C9E),
                badge_bg: rgb(0x434C5E),
                red: rgb(0xBF616A),
                green: rgb(0xA3BE8C),
                yellow: rgb(0xEBCB8B),
                blue: rgb(0x81A1C1),
                magenta: rgb(0xB48EAD),
                cyan: rgb(0x88C0D0),
                white: rgb(0xD8DEE9),
                bold: rgb(0xECEFF4),
                sel_bg: rgb(0x434C5E),
                del_bg: rgb(0x522D36),
                accent: rgb(0x88C0D0),
            },
            "dracula" => Self {
                name: static_name,
                label: "Dracula".to_string(),
                bg: rgb(0x282A36),
                surface: rgb(0x21222C),
                border: rgb(0x44475A),
                muted: rgb(0x7C88B2),
                badge_bg: rgb(0x343746),
                red: rgb(0xFF5555),
                green: rgb(0x50FA7B),
                yellow: rgb(0xF1FA8C),
                blue: rgb(0x8BE9FD),
                magenta: rgb(0xFF79C6),
                cyan: rgb(0x8BE9FD),
                white: rgb(0xF8F8F2),
                bold: rgb(0xFFFFFF),
                sel_bg: rgb(0x44475A),
                del_bg: rgb(0x562834),
                accent: rgb(0xBD93F9),
            },
            "gruvbox" => Self {
                name: static_name,
                label: "Gruvbox".to_string(),
                bg: rgb(0x282828),
                surface: rgb(0x32302F),
                border: rgb(0x504945),
                muted: rgb(0x928374),
                badge_bg: rgb(0x3C3836),
                red: rgb(0xFB4934),
                green: rgb(0xB8BB26),
                yellow: rgb(0xFABD2F),
                blue: rgb(0x83A598),
                magenta: rgb(0xD3869B),
                cyan: rgb(0x8EC07C),
                white: rgb(0xEBDBB2),
                bold: rgb(0xFBF1C7),
                sel_bg: rgb(0x453E3B),
                del_bg: rgb(0x562420),
                accent: rgb(0xFABD2F),
            },
            "tokyo-night" => Self {
                name: static_name,
                label: "TokyoNight".to_string(),
                bg: rgb(0x1A1B26),
                surface: rgb(0x24283B),
                border: rgb(0x3B4261),
                muted: rgb(0x737AA2),
                badge_bg: rgb(0x292E42),
                red: rgb(0xF7768E),
                green: rgb(0x9ECE6A),
                yellow: rgb(0xE0AF68),
                blue: rgb(0x7AA2F7),
                magenta: rgb(0xBB9AF7),
                cyan: rgb(0x7DCFFF),
                white: rgb(0xC0CAF5),
                bold: rgb(0xE6ECFF),
                sel_bg: rgb(0x2F354D),
                del_bg: rgb(0x4B2232),
                accent: rgb(0x7AA2F7),
            },
            "catppuccin" => Self {
                name: static_name,
                label: "Catppuccin".to_string(),
                bg: rgb(0x1E1E2E),
                surface: rgb(0x262637),
                border: rgb(0x45475A),
                muted: rgb(0x7F849C),
                badge_bg: rgb(0x313244),
                red: rgb(0xF38BA8),
                green: rgb(0xA6E3A1),
                yellow: rgb(0xF9E2AF),
                blue: rgb(0x89B4FA),
                magenta: rgb(0xCBA6F7),
                cyan: rgb(0x94E2D5),
                white: rgb(0xCDD6F4),
                bold: rgb(0xF5F7FF),
                sel_bg: rgb(0x36384E),
                del_bg: rgb(0x4E2538),
                accent: rgb(0xCBA6F7),
            },
            "ayu" => Self {
                name: static_name,
                label: "Ayu".to_string(),
                bg: rgb(0x1F2430),
                surface: rgb(0x242936),
                border: rgb(0x3B4254),
                muted: rgb(0x707A8C),
                badge_bg: rgb(0x2D3445),
                red: rgb(0xF28779),
                green: rgb(0xBAE67E),
                yellow: rgb(0xFFCC66),
                blue: rgb(0x73D0FF),
                magenta: rgb(0xD4BFFF),
                cyan: rgb(0x95E6CB),
                white: rgb(0xCBCCC6),
                bold: rgb(0xF8F9FA),
                sel_bg: rgb(0x33415E),
                del_bg: rgb(0x4F252D),
                accent: rgb(0xFFCC66),
            },
            _ => return None,
        };
        Some(palette)
    }

    pub fn index(&self) -> usize {
        THEME_NAMES
            .iter()
            .position(|&n| n == self.name)
            .unwrap_or(0)
    }
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self::by_name("dark").expect("dark theme always exists")
    }
}

pub fn theme_file_for_config(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".theme")
}

pub fn load_theme(config_path: &Path) -> ThemePalette {
    let path = theme_file_for_config(config_path);
    if let Ok(raw) = fs::read_to_string(path) {
        let name = raw.trim();
        if let Some(theme) = ThemePalette::by_name(name) {
            return theme;
        }
    }
    ThemePalette::default()
}

pub fn save_theme(config_path: &Path, theme_name: &str) -> Result<(), AppError> {
    let path = theme_file_for_config(config_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{theme_name}\n"))?;
    Ok(())
}
