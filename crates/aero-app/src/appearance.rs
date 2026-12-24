//! 外观偏好（`ui_design.md` 13）。存在应用级 `state.toml` 里：
//! 工作区把偏好写进这里的全局，窗口与编辑器读它。

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Global, SharedString, Window};

use crate::paths::ThemePreference;

pub const DEFAULT_BODY_FONT_SIZE: f32 = 16.;
pub const DEFAULT_COLUMN_WIDTH: f32 = 720.;
pub const MIN_BODY_FONT_SIZE: f32 = 12.;
pub const MAX_BODY_FONT_SIZE: f32 = 28.;
pub const MIN_COLUMN_WIDTH: f32 = 480.;
pub const MAX_COLUMN_WIDTH: f32 = 1200.;

/// 当前的外观偏好。
#[derive(Clone, Debug, PartialEq)]
pub struct Appearance {
    pub theme: ThemePreference,
    /// 正文字体；`None` 是跟随主题的界面字体。
    pub body_font_family: Option<SharedString>,
    pub body_font_size: f32,
    pub column_width: f32,
}

impl Default for Appearance {
    fn default() -> Self {
        Self::normalized(None, None)
    }
}

impl Global for Appearance {}

impl Appearance {
    /// 把持久状态里的取值收进范围内：没写过的用默认值，越界的夹到边界。
    pub fn normalized(body_font_size: Option<f32>, column_width: Option<f32>) -> Self {
        Self::from_state(ThemePreference::default(), None, body_font_size, column_width)
    }

    /// `state.toml` 里的四项偏好；字体名去掉首尾空白，空串当作没写。
    pub fn from_state(
        theme: ThemePreference,
        body_font_family: Option<&str>,
        body_font_size: Option<f32>,
        column_width: Option<f32>,
    ) -> Self {
        Self {
            theme,
            body_font_family: body_font_family
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(SharedString::from),
            body_font_size: body_font_size
                .unwrap_or(DEFAULT_BODY_FONT_SIZE)
                .clamp(MIN_BODY_FONT_SIZE, MAX_BODY_FONT_SIZE),
            column_width: column_width
                .unwrap_or(DEFAULT_COLUMN_WIDTH)
                .clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH),
        }
    }
}

pub fn appearance(cx: &App) -> Appearance {
    cx.try_global::<Appearance>().cloned().unwrap_or_default()
}

pub fn set_appearance(next: Appearance, cx: &mut App) {
    cx.set_global(next);
}

/// 按偏好切换主题：跟随系统时同步系统外观，否则固定浅色 / 深色。
pub fn apply_theme(preference: ThemePreference, window: Option<&mut Window>, cx: &mut App) {
    match preference {
        ThemePreference::System => Theme::sync_system_appearance(window, cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, window, cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, window, cx),
    }
    crate::colors::apply_text_selection(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_clamps_font_size_and_column_width_and_keeps_defaults() {
        let default = Appearance::default();
        assert_eq!(default.body_font_size, DEFAULT_BODY_FONT_SIZE);
        assert_eq!(default.column_width, DEFAULT_COLUMN_WIDTH);
        let clamped = Appearance::normalized(Some(4.), Some(5000.));
        assert_eq!(clamped.body_font_size, MIN_BODY_FONT_SIZE);
        assert_eq!(clamped.column_width, MAX_COLUMN_WIDTH);
        let unset = Appearance::normalized(None, None);
        assert_eq!(unset.body_font_size, DEFAULT_BODY_FONT_SIZE);
        assert_eq!(unset.column_width, DEFAULT_COLUMN_WIDTH);
    }
}
