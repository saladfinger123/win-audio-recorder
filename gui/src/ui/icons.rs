use gpui::{AssetSource, SharedString, prelude::*, px, rgb, svg};
use std::borrow::Cow;

// ============================================================================
// 内置纯内存线性 SVG 图标资源（统一 1.4–1.5px 笔划，零外部依赖）
// ============================================================================

pub(crate) const ICON_SPEAKER: &str = "icons/speaker.svg";
pub(crate) const ICON_MIC: &str = "icons/mic.svg";
pub(crate) const ICON_MIC_OFF: &str = "icons/mic-off.svg";
pub(crate) const ICON_REFRESH: &str = "icons/refresh.svg";
pub(crate) const ICON_FOLDER: &str = "icons/folder.svg";
pub(crate) const ICON_COPY: &str = "icons/copy.svg";
pub(crate) const ICON_CHEVRON_DOWN: &str = "icons/chevron-down.svg";
pub(crate) const ICON_CHEVRON_UP: &str = "icons/chevron-up.svg";
pub(crate) const ICON_CHECK: &str = "icons/check.svg";
pub(crate) const ICON_TRASH: &str = "icons/trash.svg";
pub(crate) const ICON_SUN: &str = "icons/sun.svg";
pub(crate) const ICON_MOON: &str = "icons/moon.svg";
pub(crate) const ICON_TRAY: &str = "icons/tray.svg";
pub(crate) const ICON_BELL: &str = "icons/bell.svg";
pub(crate) const ICON_BELL_OFF: &str = "icons/bell-off.svg";
pub(crate) const ICON_CLOSE: &str = "icons/close.svg";
pub(crate) const ICON_SLIDERS: &str = "icons/sliders.svg";
pub(crate) const ICON_EXTERNAL: &str = "icons/external.svg";
pub(crate) const ICON_COMPACT: &str = "icons/compact.svg";
pub(crate) const ICON_EXPAND: &str = "icons/expand.svg";
pub(crate) const ICON_PIN: &str = "icons/pin.svg";
pub(crate) const ICON_PIN_OFF: &str = "icons/pin-off.svg";
pub(crate) const ICON_DOWNLOAD: &str = "icons/download.svg";
pub(crate) const ICON_ALERT: &str = "icons/alert.svg";

pub(crate) const EMBEDDED_ICONS: &[(&str, &[u8])] = &[
    (
        ICON_SPEAKER,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 6.2H5L8.5 3.2V12.8L5 9.8H2.5V6.2Z"/><path d="M11 5.8C11.9 6.6 12.4 7.3 12.4 8C12.4 8.7 11.9 9.4 11 10.2"/><path d="M12.8 4C14.1 5.1 14.7 6.5 14.7 8C14.7 9.5 14.1 10.9 12.8 12"/></svg>"##,
    ),
    (
        ICON_MIC,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="5.75" y="2" width="4.5" height="7" rx="2.25"/><path d="M3.5 7.5A4.5 4.5 0 0 0 12.5 7.5"/><path d="M8 12V14.2"/><path d="M5.75 14.2H10.25"/></svg>"##,
    ),
    (
        ICON_MIC_OFF,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M5.75 4.5V4.25A2.25 2.25 0 0 1 10.25 4.25V7.5"/><path d="M5.75 7.5C5.75 8.74 6.76 9.75 8 9.75C8.5 9.75 8.96 9.58 9.33 9.3"/><path d="M3.5 7.5A4.5 4.5 0 0 0 10.7 11.1"/><path d="M8 12V14.2"/><path d="M5.75 14.2H10.25"/><path d="M2.2 2.2L13.8 13.8"/></svg>"##,
    ),
    (
        ICON_REFRESH,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M13.2 8A5.2 5.2 0 1 1 11.7 4.3"/><path d="M12.2 2.2V4.9H9.5"/></svg>"##,
    ),
    (
        ICON_FOLDER,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2 4.2C2 3.54 2.54 3 3.2 3H6.2L7.6 4.6H12.8C13.46 4.6 14 5.14 14 5.8V11.8C14 12.46 13.46 13 12.8 13H3.2C2.54 13 2 12.46 2 11.8V4.2Z"/></svg>"##,
    ),
    (
        ICON_COPY,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="5.5" y="5.5" width="8" height="8" rx="1.4"/><path d="M3.8 10.5H3.5A1.2 1.2 0 0 1 2.3 9.3V3.5A1.2 1.2 0 0 1 3.5 2.3H9.3A1.2 1.2 0 0 1 10.5 3.5V3.8"/></svg>"##,
    ),
    (
        ICON_CHEVRON_DOWN,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4.2 6.2L8 10L11.8 6.2"/></svg>"##,
    ),
    (
        ICON_CHEVRON_UP,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4.2 9.8L8 6L11.8 9.8"/></svg>"##,
    ),
    (
        ICON_CHECK,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M3.2 8.4L6.4 11.6L12.8 4.6"/></svg>"##,
    ),
    (
        ICON_TRASH,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2.8 4.4H13.2"/><path d="M6 4.4V3.1C6 2.66 6.36 2.3 6.8 2.3H9.2C9.64 2.3 10 2.66 10 3.1V4.4"/><path d="M4.2 4.4L4.8 12.6C4.85 13.22 5.36 13.7 5.98 13.7H10.02C10.64 13.7 11.15 13.22 11.2 12.6L11.8 4.4"/><path d="M6.7 7.1V11"/><path d="M9.3 7.1V11"/></svg>"##,
    ),
    (
        ICON_SUN,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="2.7"/><path d="M8 2V3.2"/><path d="M8 12.8V14"/><path d="M2 8H3.2"/><path d="M12.8 8H14"/><path d="M3.75 3.75L4.6 4.6"/><path d="M11.4 11.4L12.25 12.25"/><path d="M12.25 3.75L11.4 4.6"/><path d="M4.6 11.4L3.75 12.25"/></svg>"##,
    ),
    (
        ICON_MOON,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M12.9 10.1A5.2 5.2 0 0 1 5.9 3.1A5.4 5.4 0 1 0 12.9 10.1Z"/></svg>"##,
    ),
    (
        ICON_TRAY,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.6V9.8"/><path d="M5.4 7.4L8 10L10.6 7.4"/><path d="M2.6 10.6V12.2C2.6 12.86 3.14 13.4 3.8 13.4H12.2C12.86 13.4 13.4 12.86 13.4 12.2V10.6"/></svg>"##,
    ),
    (
        ICON_BELL,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4.2 6.6A3.8 3.8 0 0 1 11.8 6.6C11.8 9.4 13 10.6 13.4 11.2H2.6C3 10.6 4.2 9.4 4.2 6.6Z"/><path d="M6.6 13.1C6.95 13.65 7.44 13.9 8 13.9C8.56 13.9 9.05 13.65 9.4 13.1"/></svg>"##,
    ),
    (
        ICON_BELL_OFF,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M5.4 3.9A3.8 3.8 0 0 1 11.8 6.6C11.8 8.2 12.2 9.2 12.6 9.9"/><path d="M4.2 6.6C4.2 9.4 3 10.6 2.6 11.2H10.4"/><path d="M6.6 13.1C6.95 13.65 7.44 13.9 8 13.9C8.56 13.9 9.05 13.65 9.4 13.1"/><path d="M2.2 2.2L13.8 13.8"/></svg>"##,
    ),
    (
        ICON_CLOSE,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round"><path d="M4.2 4.2L11.8 11.8"/><path d="M11.8 4.2L4.2 11.8"/></svg>"##,
    ),
    (
        ICON_SLIDERS,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round"><path d="M2.5 5H6.2"/><path d="M9.8 5H13.5"/><circle cx="8" cy="5" r="1.8"/><path d="M2.5 11H8.2"/><path d="M11.8 11H13.5"/><circle cx="10" cy="11" r="1.8"/></svg>"##,
    ),
    (
        ICON_EXTERNAL,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M6.4 9.6L13.2 2.8"/><path d="M9.2 2.8H13.2V6.8"/><path d="M12.4 9.4V12.2C12.4 12.86 11.86 13.4 11.2 13.4H3.8C3.14 13.4 2.6 12.86 2.6 12.2V4.8C2.6 4.14 3.14 3.6 3.8 3.6H6.6"/></svg>"##,
    ),
    (
        ICON_COMPACT,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2.2" y="2.8" width="11.6" height="10.4" rx="1.6"/><rect x="7.4" y="8.2" width="4.6" height="3.2" rx="0.8"/></svg>"##,
    ),
    (
        ICON_EXPAND,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M9.6 2.8H13.2V6.4"/><path d="M13.2 2.8L8.8 7.2"/><path d="M6.4 13.2H2.8V9.6"/><path d="M2.8 13.2L7.2 8.8"/></svg>"##,
    ),
    (
        ICON_PIN,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M5.2 2.8H10.8"/><path d="M6 2.8V6.2L4.2 8.8H11.8L10 6.2V2.8"/><path d="M8 8.8V13.6"/></svg>"##,
    ),
    (
        ICON_PIN_OFF,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M5.8 2.8H10.8"/><path d="M10 2.8V6.2L11.2 8"/><path d="M5.2 8.8H9.2"/><path d="M8 8.8V13.6"/><path d="M2.4 2.4L13.6 13.6"/></svg>"##,
    ),
    (
        ICON_DOWNLOAD,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.4V10.2"/><path d="M5.2 7.6L8 10.4L10.8 7.6"/><path d="M2.6 12.6H13.4"/></svg>"##,
    ),
    (
        ICON_ALERT,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.3L13.8 12.8H2.2L8 2.3Z"/><path d="M8 6.3V9.3"/><path d="M8 11.2V11.3"/></svg>"##,
    ),
];

pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(EMBEDDED_ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let prefix = path.trim_end_matches('/');
        Ok(EMBEDDED_ICONS
            .iter()
            .filter(|(name, _)| prefix.is_empty() || name.starts_with(prefix))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

pub(crate) fn icon(path: &'static str, sz: f32, color_hex: u32) -> impl IntoElement {
    svg()
        .path(path)
        .size(px(sz))
        .flex_none()
        .text_color(rgb(color_hex))
}
