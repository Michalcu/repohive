//! Small helpers for the user interface.

use std::time::SystemTime;

use chrono::{DateTime, Local, TimeZone};
use slint::Color;
use slint::winit_030::WinitWindowAccessor;

/// "cs" when the system language is Czech, otherwise "en".
pub fn system_language() -> String {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty()
        {
            return if value.to_ascii_lowercase().starts_with("cs") {
                "cs".into()
            } else {
                "en".into()
            };
        }
    }
    "en".into()
}

pub fn parse_color(hex: &str) -> Color {
    let hex = hex.trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16).unwrap_or(0x888888);
    Color::from_rgb_u8((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

pub fn format_time_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    match Local.timestamp_millis_opt(ms).single() {
        Some(time) => time.format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

pub fn format_system_time(time: SystemTime) -> String {
    let time: DateTime<Local> = time.into();
    time.format("%Y-%m-%d %H:%M").to_string()
}

pub fn format_unix(seconds: i64) -> String {
    match Local.timestamp_opt(seconds, 0).single() {
        Some(time) => time.format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

/// Shows a window on top and gives it the keyboard focus.
pub fn bring_forward(window: &slint::Window) {
    window.set_minimized(false);
    window.with_winit_window(|winit| winit.focus_window());
}

pub fn window_has_focus(window: &slint::Window) -> bool {
    window
        .with_winit_window(|winit| winit.has_focus())
        .unwrap_or(true)
}

/// An RGBA image as PNG.
pub fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Quotes a word for the shell that runs the status line command.
pub fn shell_quote(text: &str) -> String {
    if cfg!(windows) {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// The status line command: this program, which passes the state of the
/// session to the hook server. `None` when the program path is unknown.
pub fn status_line_command(status_url: &str) -> Option<String> {
    let executable = std::env::current_exe().ok()?;
    Some(format!(
        "{} {} {}",
        shell_quote(&executable.to_string_lossy()),
        crate::STATUS_LINE_FLAG,
        shell_quote(status_url)
    ))
}

/// The monospace font for diffs and paths in the user interface.
pub fn mono_font() -> &'static str {
    if cfg!(windows) {
        "Consolas"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "DejaVu Sans Mono"
    }
}

/// Accent colors offered in the settings, besides the system accent.
pub const ACCENTS: &[&str] = &[
    "#4c8dff", "#39c5e0", "#3fb86b", "#a371f7", "#f06fae", "#f0883e",
];

/// The accent for `Theme.chosen-accent`: transparent follows the system.
pub fn accent_color(accent: &str) -> Color {
    if accent.trim().is_empty() {
        Color::from_argb_u8(0, 0, 0, 0)
    } else {
        parse_color(accent.trim())
    }
}

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const SOURCE_URL: &str = "https://github.com/Michalcu/repohive";

/// The files of the newest GitHub release: latest.json, its signature and
/// the packages it names.
pub const GITHUB_UPDATES: &str = "https://github.com/Michalcu/repohive/releases/latest/download/";

/// The list of third-party licenses: next to the program (Windows, zip),
/// in the package documentation (Linux), or else on the project page.
pub fn third_party_licenses() -> String {
    const NAME: &str = "THIRD-PARTY-LICENSES.html";
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()))
    {
        candidates.push(dir.join(NAME));
        candidates.push(dir.join("../share/doc/repohive").join(NAME));
    }
    candidates.push(std::path::PathBuf::from("/usr/share/doc/repohive").join(NAME));
    candidates.push(std::path::PathBuf::from("/usr/share/licenses/repohive").join(NAME));
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{SOURCE_URL}/blob/main/docs/{NAME}"))
}
