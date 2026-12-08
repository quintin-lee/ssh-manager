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
    pub label: &'static str,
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

impl ThemePalette {
    pub fn by_name(name: &str) -> Option<Self> {
        let p = match name {
            "dark" => (196, 40, 220, 39, 141, 44, 252, 255, 236, 39, "深色"),
            "light" => (160, 28, 136, 26, 127, 30, 235, 232, 254, 26, "亮色"),
            "ocean" => (203, 43, 221, 39, 111, 45, 253, 255, 24, 39, "海洋"),
            "sunset" => (196, 179, 214, 208, 175, 222, 254, 255, 52, 208, "日落"),
            "forest" => (167, 71, 179, 36, 108, 79, 253, 255, 22, 71, "森林"),
            "monokai" => (197, 148, 221, 81, 141, 81, 255, 231, 237, 148, "Monokai"),
            "nord" => (203, 108, 222, 110, 139, 116, 253, 255, 238, 110, "Nord"),
            "dracula" => (203, 84, 228, 141, 212, 117, 255, 231, 238, 141, "Dracula"),
            "gruvbox" => (167, 142, 214, 109, 175, 108, 223, 229, 237, 214, "Gruvbox"),
            "tokyo-night" => (
                203,
                114,
                221,
                111,
                176,
                80,
                253,
                255,
                237,
                111,
                "TokyoNight",
            ),
            "catppuccin" => (
                211,
                150,
                223,
                117,
                183,
                116,
                254,
                255,
                238,
                183,
                "Catppuccin",
            ),
            "ayu" => (203, 150, 221, 75, 177, 80, 253, 255, 237, 221, "Ayu"),
            _ => return None,
        };
        let static_name = THEME_NAMES.iter().copied().find(|&n| n == name)?;
        Some(Self {
            name: static_name,
            label: p.10,
            red: Color::Indexed(p.0),
            green: Color::Indexed(p.1),
            yellow: Color::Indexed(p.2),
            blue: Color::Indexed(p.3),
            magenta: Color::Indexed(p.4),
            cyan: Color::Indexed(p.5),
            white: Color::Indexed(p.6),
            bold: Color::Indexed(p.7),
            sel_bg: Color::Indexed(p.8),
            del_bg: Color::Indexed(52),
            accent: Color::Indexed(p.9),
        })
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
