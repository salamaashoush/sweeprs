use ratatui::style::Color;

pub const BG: Color = Color::Rgb(36, 40, 59);
pub const FG: Color = Color::Rgb(169, 177, 214);
pub const ACCENT: Color = Color::Rgb(122, 162, 247);
pub const GREEN: Color = Color::Rgb(158, 206, 106);
pub const YELLOW: Color = Color::Rgb(224, 175, 104);
pub const RED: Color = Color::Rgb(247, 118, 142);
pub const DIM: Color = Color::Rgb(86, 95, 137);
pub const SURFACE: Color = Color::Rgb(52, 56, 78);
pub const BORDER: Color = Color::Rgb(61, 66, 91);

pub const SAFE_COLOR: Color = GREEN;
pub const CAUTION_COLOR: Color = YELLOW;
pub const DANGER_COLOR: Color = RED;
pub const ERROR_COLOR: Color = Color::Rgb(187, 154, 247);

pub const BAR_FILL: Color = Color::Rgb(86, 95, 137);

pub fn safety_color(safety: crate::scanner::entry::SafetyLevel) -> Color {
    use crate::scanner::entry::SafetyLevel;
    match safety {
        SafetyLevel::Safe => SAFE_COLOR,
        SafetyLevel::Caution => CAUTION_COLOR,
        SafetyLevel::Danger => DANGER_COLOR,
        SafetyLevel::Error => ERROR_COLOR,
    }
}

/// Growing is the bad news here.
pub fn growth_color(growth: Option<i64>) -> Color {
    if growth.is_some_and(|g| g > 0) {
        RED
    } else {
        GREEN
    }
}
