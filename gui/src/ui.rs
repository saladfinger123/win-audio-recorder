use crate::audio::{OutputFormat, RecordingResult, WAVEFORM_BARS};
use crate::platform::{format_hms, format_size, open_and_select_file, open_folder};
use crate::state::{RecorderStore, ThemeMode};
use gpui::{
    Animation, AnimationExt as _, AssetSource, Bounds, Context, Entity, FocusHandle, FontFeatures,
    FontWeight, KeyDownEvent, Pixels, Render, SharedString, SpringAnimation, SpringConfig,
    Subscription, Window, div, prelude::*, pulsating_between, px, rgb, rgba, size, svg,
};
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

pub const DEFAULT_WINDOW_WIDTH: f32 = 464.0;
pub const INITIAL_WINDOW_HEIGHT: f32 = 644.0;
pub const MIN_WINDOW_WIDTH: f32 = 420.0;
pub const MIN_WINDOW_HEIGHT: f32 = 380.0;

const SCREEN_CHROME_MARGIN: f32 = 72.0;
const AUTO_RESIZE_EPSILON: f32 = 1.0;
const VIEWPORT_SYNC_EPSILON: f32 = 2.0;
const METER_SEGMENTS: usize = 24;
const ESC_DOUBLE_PRESS_WINDOW_SECS: f32 = 2.0;

const METER_ATTACK_TAU_SECS: f32 = 0.025;
const METER_RELEASE_PER_SEC: f32 = 2.2;
const METER_PEAK_HOLD_SECS: f32 = 0.65;
const METER_PEAK_FALL_PER_SEC: f32 = 1.1;

/// 硬件音频电平表弹道状态：快起、慢落，带峰值保持（Peak Hold），严格按时间步长推进。
#[derive(Debug, Clone, Copy, Default)]
struct MeterBallistics {
    display: f32,
    peak: f32,
    peak_hold_secs: f32,
}

impl MeterBallistics {
    fn reset(&mut self) {
        self.display = 0.0;
        self.peak = 0.0;
        self.peak_hold_secs = 0.0;
    }

    fn update(&mut self, target: f32, dt_secs: f32) {
        let target = target.clamp(0.0, 1.0);
        let dt = dt_secs.clamp(0.0, 0.15);

        if target >= self.display {
            let alpha = if dt <= 0.0 {
                0.0
            } else {
                1.0 - (-dt / METER_ATTACK_TAU_SECS).exp()
            };
            self.display += (target - self.display) * alpha;
            if (target - self.display).abs() < 0.005 {
                self.display = target;
            }
        } else {
            self.display = (self.display - METER_RELEASE_PER_SEC * dt).max(target);
        }

        if self.display >= self.peak {
            self.peak = self.display;
            self.peak_hold_secs = METER_PEAK_HOLD_SECS;
        } else if self.peak_hold_secs > 0.0 {
            self.peak_hold_secs = (self.peak_hold_secs - dt).max(0.0);
        } else {
            self.peak = (self.peak - METER_PEAK_FALL_PER_SEC * dt).max(self.display);
        }
    }
}

fn recording_pulse_animation() -> Animation {
    Animation::new(Duration::from_millis(1400))
        .repeat_synced()
        .with_easing(pulsating_between(0.32, 1.0))
        .with_max_fps(24.0)
}

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) const FONT_UI: &str = "Microsoft YaHei UI";
pub(crate) const FONT_MONO: &str = "Cascadia Mono";

static TABULAR_NUMS: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".to_string(), 1)])));

pub(crate) fn tnum() -> FontFeatures {
    TABULAR_NUMS.clone()
}

// ============================================================================
// 内置纯内存线性 SVG 图标资源（统一 1.4px 笔划，零外部依赖）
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

const EMBEDDED_ICONS: &[(&str, &[u8])] = &[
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

// ============================================================================
// Teenage Engineering（Field 拉丝铝 / Obsidian 炭黑）AA 高对比度双色板 Token
// ============================================================================

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub chassis_bg: u32,
    pub panel_bg: u32,
    pub panel_hover: u32,
    pub well_bg: u32,
    pub oled_bg: u32,
    pub oled_border: u32,
    pub grid_line: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub keycap_bg: u32,
    pub keycap_border: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub accent_active: u32,
    pub accent_tint: u32,
    pub accent_border: u32,
    pub action_bg: u32,
    pub action_hover: u32,
    pub action_active: u32,
    pub action_fg: u32,
    pub action_fg_muted: u32,
    pub toggle_on: u32,
    pub toggle_off: u32,
    pub toggle_thumb: u32,
    pub warn_bg: u32,
    pub warn_border: u32,
    pub warn_fg: u32,
    pub err_bg: u32,
    pub err_border: u32,
    pub err_fg: u32,
}

impl Palette {
    pub(crate) fn for_theme(mode: ThemeMode) -> Self {
        match mode {
            // Field 拉丝铝亮色：次级文本 >= 7.5:1，辅助文本 >= 5.0:1（WCAG AA）
            ThemeMode::Field => Self {
                chassis_bg: 0xECEBE6,
                panel_bg: 0xE2E1DB,
                panel_hover: 0xD6D5CE,
                well_bg: 0xD8D6CE,
                oled_bg: 0x141518,
                oled_border: 0x2B2E36,
                grid_line: 0xCFCFC8,
                text_primary: 0x18181B,
                text_secondary: 0x4A4A50,
                text_muted: 0x5E5E64,
                keycap_bg: 0xF5F4F0,
                keycap_border: 0xC4C3BB,
                accent: 0xFF4D00,
                accent_hover: 0xE64500,
                accent_active: 0xCC3D00,
                accent_tint: 0xFF4D001A,
                accent_border: 0xFF4D0066,
                action_bg: 0x18181B,
                action_hover: 0x2B2B30,
                action_active: 0x0F0F12,
                action_fg: 0xF5F4F0,
                action_fg_muted: 0xB4B3AD,
                toggle_on: 0x18181B,
                toggle_off: 0xBCBBB3,
                toggle_thumb: 0xF5F4F0,
                warn_bg: 0xE8E1CF,
                warn_border: 0xBD9F5A,
                warn_fg: 0x5C420E,
                err_bg: 0xF2DFD7,
                err_border: 0xFF4D0066,
                err_fg: 0x8F2800,
            },
            // Obsidian 炭黑暗色：次级文本 >= 7.8:1，辅助文本 >= 5.5:1（WCAG AA）
            ThemeMode::Obsidian => Self {
                chassis_bg: 0x16171A,
                panel_bg: 0x1E2025,
                panel_hover: 0x272A32,
                well_bg: 0x101114,
                oled_bg: 0x0E0F12,
                oled_border: 0x262932,
                grid_line: 0x2B2E36,
                text_primary: 0xF2F2F0,
                text_secondary: 0xA6AAB5,
                text_muted: 0x8A8E98,
                keycap_bg: 0x24272F,
                keycap_border: 0x383C47,
                accent: 0xFF4D00,
                accent_hover: 0xE64500,
                accent_active: 0xCC3D00,
                accent_tint: 0xFF4D0024,
                accent_border: 0xFF4D0077,
                action_bg: 0xF2F2F0,
                action_hover: 0xDFDFDA,
                action_active: 0xCECEC8,
                action_fg: 0x141518,
                action_fg_muted: 0x52545C,
                toggle_on: 0xF2F2F0,
                toggle_off: 0x363A45,
                toggle_thumb: 0x16171A,
                warn_bg: 0x262116,
                warn_border: 0x846529,
                warn_fg: 0xECC980,
                err_bg: 0x2B1813,
                err_border: 0xFF4D0077,
                err_fg: 0xFFA480,
            },
        }
    }
}

// OLED 内部恒定高对比度读数色板
const OLED_TEXT_BRIGHT: u32 = 0xF4F4F1;
const OLED_TEXT_STANDBY: u32 = 0xD6D8DE;
const OLED_TEXT_MUTED: u32 = 0x8E93A0;
const OLED_HAIRLINE: u32 = 0x242730;
const OLED_WAVE_IDLE: u32 = 0x2A2E38;
const OLED_WAVE_ACTIVE: u32 = 0xECECE8;
const OLED_SEG_OFF: u32 = 0x242730;
const OLED_SEG_NOMINAL: u32 = 0x9BC2A8;
const OLED_SEG_AMBER: u32 = 0xF59E0B;
const OLED_ACCENT: u32 = 0xFF4D00;

// ============================================================================
// 主窗口视图（绑定 App 级 RecorderStore，销毁主窗口不丢失录音状态）
// ============================================================================

pub struct RecorderView {
    pub focus_handle: FocusHandle,
    store: Entity<RecorderStore>,
    show_output_picker: bool,
    show_input_picker: bool,
    sys_meter: MeterBallistics,
    mic_meter: MeterBallistics,
    last_meter_tick: Option<Instant>,
    last_auto_height: Rc<Cell<Option<f32>>>,
    _store_sub: Subscription,
}

impl RecorderView {
    pub fn new(store: Entity<RecorderStore>, cx: &mut Context<Self>) -> Self {
        let store_sub = cx.observe(&store, |this, store, cx| {
            if store.read(cx).is_recording() {
                this.show_output_picker = false;
                this.show_input_picker = false;
            }
            cx.notify();
        });
        Self {
            focus_handle: cx.focus_handle(),
            store,
            show_output_picker: false,
            show_input_picker: false,
            sys_meter: MeterBallistics::default(),
            mic_meter: MeterBallistics::default(),
            last_meter_tick: None,
            last_auto_height: Rc::new(Cell::new(None)),
            _store_sub: store_sub,
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // 忽略系统按键长按自动连发，防止按住 Esc 击穿双按保护或按住 Enter 保存后立即误开新录音
        if event.is_held {
            return;
        }
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                self.store.update(cx, |store, cx| {
                    if store.has_pending() {
                        store.confirm_save_pending(cx);
                    } else if !store.is_recording() {
                        store.start_recording(cx);
                    }
                });
            }
            "r" => {
                self.store.update(cx, |store, cx| {
                    if !store.is_recording() {
                        store.refresh_devices(cx);
                    }
                });
            }
            "escape" => {
                if !self.store.read(cx).is_recording() {
                    if self.show_output_picker || self.show_input_picker {
                        self.show_output_picker = false;
                        self.show_input_picker = false;
                        cx.notify();
                    }
                    return;
                }
                self.store.update(cx, |store, cx| {
                    if store.is_recording() {
                        if store.esc_detector.feed_esc(Instant::now()) {
                            store.stop_recording(cx);
                        } else {
                            cx.notify();
                        }
                    }
                });
            }
            _ => {}
        }
    }
}

impl Render for RecorderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            theme,
            is_recording,
            has_pending,
            has_saved,
            format,
            mic_available,
            include_mic,
            meeting_reminder_enabled,
            copied_to_clipboard,
            elapsed_secs,
            live_bytes,
            sys_level,
            mic_level,
            waveform,
            active_warnings,
            error_message,
            pending_save,
            last_result,
            esc_remaining,
            output_name,
            input_name,
            outputs,
            inputs,
            selected_output_id,
            selected_input_id,
            recordings_dir,
        ) = {
            let store = self.store.read(cx);
            let now = Instant::now();
            let esc_rem = if store.is_recording() {
                store.esc_detector.remaining_secs(now)
            } else {
                None
            };
            let (live_bytes, sys_lvl, mic_lvl, wf, warns) =
                if let Some(active) = store.active.as_ref() {
                    (
                        active.metrics.bytes_written.load(Ordering::Relaxed),
                        active.metrics.sys_level(),
                        active.metrics.mic_level(),
                        active.metrics.waveform_snapshot(),
                        active.metrics.warnings_snapshot(),
                    )
                } else if let Some(pending) = store.pending_save.as_ref() {
                    (
                        pending.file_size_bytes,
                        0.0,
                        0.0,
                        vec![0.0; WAVEFORM_BARS],
                        Vec::new(),
                    )
                } else {
                    (0, 0.0, 0.0, vec![0.0; WAVEFORM_BARS], Vec::new())
                };
            (
                store.theme,
                store.is_recording(),
                store.has_pending(),
                store.last_result.is_some(),
                store.format,
                !store.devices.inputs.is_empty(),
                store.include_mic,
                store.meeting_reminder_enabled,
                store.copied_to_clipboard,
                store.current_elapsed_secs(),
                live_bytes,
                sys_lvl,
                mic_lvl,
                wf,
                warns,
                store.error_message.clone(),
                store.pending_save.clone(),
                store.last_result.clone(),
                esc_rem,
                store.current_output_name(),
                store.current_input_name(),
                store.devices.outputs.clone(),
                store.devices.inputs.clone(),
                store.selected_output_id.clone(),
                store.selected_input_id.clone(),
                store.recordings_dir.clone(),
            )
        };

        let p = Palette::for_theme(theme);
        let oled_format = pending_save.as_ref().map(|res| res.format).unwrap_or(format);
        let mic_active = include_mic && mic_available;
        let last_auto_height = Rc::clone(&self.last_auto_height);

        let now = Instant::now();
        let dt = self
            .last_meter_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
            .unwrap_or(0.033);
        self.last_meter_tick = Some(now);
        if is_recording {
            self.sys_meter.update(sys_level, dt);
            if mic_active {
                self.mic_meter.update(mic_level, dt);
            } else {
                self.mic_meter.reset();
            }
        } else {
            self.sys_meter.reset();
            self.mic_meter.reset();
        }
        let sys_meter = self.sys_meter;
        let mic_meter = self.mic_meter;

        div()
            .id("recorder-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.chassis_bg))
            .text_color(rgb(p.text_primary))
            .font_family(FONT_UI)
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .on_children_prepainted(move |bounds, window, cx| {
                        sync_window_height_to_content(&last_auto_height, &bounds, window, cx);
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .px_4()
                            .pt_3p5()
                            .pb_4()
                            .gap_3p5()
                            // 1. 顶部精密硬件状态条（含主题切换、刷新与收起到托盘）
                            .child(self.render_top_rail(
                                p,
                                theme,
                                is_recording,
                                has_pending,
                                has_saved,
                                cx,
                            ))
                            // 2. 凹陷式 OLED 遥测视窗
                            .child(render_oled_viewport(
                                p,
                                is_recording,
                                has_pending,
                                oled_format,
                                mic_active,
                                elapsed_secs,
                                live_bytes,
                                sys_meter,
                                mic_meter,
                                &waveform,
                            ))
                            // 3. 双按 Esc 倒计时条（仅录音中首次按 Esc 时出现）
                            .when_some(esc_remaining, |el, rem| {
                                el.child(render_esc_countdown_bar(p, rem))
                            })
                            // 4. 居中物理圆形录音控制台
                            .child(self.render_transport_deck(p, is_recording, has_pending, cx))
                            // 5. 停录后待确认保存面板
                            .when_some(pending_save.as_ref(), |el, pending| {
                                el.child(self.render_pending_save_panel(p, pending, cx))
                            })
                            // 6. 运行中警告提示
                            .when(!active_warnings.is_empty(), |el| {
                                el.child(render_warning_strip(p, &active_warnings))
                            })
                            // 7. 错误提示
                            .when_some(error_message, |el, msg| {
                                el.child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .rounded(px(5.0))
                                        .bg(rgb(p.err_bg))
                                        .border_1()
                                        .border_color(rgba(p.err_border))
                                        .text_size(px(12.5))
                                        .text_color(rgb(p.err_fg))
                                        .child(msg),
                                )
                            })
                            // 8. 紧凑底部路由矩阵（1px 细线行布局）
                            .child(self.render_routing_matrix(
                                p,
                                is_recording,
                                format,
                                mic_available,
                                include_mic,
                                meeting_reminder_enabled,
                                &output_name,
                                &input_name,
                                &outputs,
                                &inputs,
                                selected_output_id.as_deref(),
                                selected_input_id.as_deref(),
                                &recordings_dir,
                                cx,
                            ))
                            // 9. 保存成功结果面板
                            .when_some(last_result.as_ref(), |el, res| {
                                el.child(self.render_saved_panel(p, res, copied_to_clipboard, cx))
                            })
                            // 10. 底部机身铭牌与版本号
                            .child(render_chassis_footer(p)),
                    ),
            )
    }
}

// ============================================================================
// 分区组件渲染
// ============================================================================

impl RecorderView {
    fn render_top_rail(
        &self,
        p: Palette,
        theme: ThemeMode,
        is_recording: bool,
        has_pending: bool,
        has_saved: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (led_color, code, label) = if is_recording {
            (p.accent, "REC", "录音中")
        } else if has_pending {
            (OLED_SEG_AMBER, "HOLD", "待确认保存")
        } else if has_saved {
            (p.text_primary, "SAVED", "已保存")
        } else {
            (p.text_muted, "STBY", "待机")
        };

        let (theme_icon, theme_label) = match theme {
            ThemeMode::Field => (ICON_MOON, "DARK"),
            ThemeMode::Obsidian => (ICON_SUN, "FIELD"),
        };

        let status_dot = div()
            .w(px(8.0))
            .h(px(8.0))
            .rounded_full()
            .bg(rgb(led_color));
        let status_dot = if is_recording {
            status_dot
                .with_animation(
                    "top-rec-led-pulse",
                    recording_pulse_animation(),
                    |el, alpha| el.opacity(alpha),
                )
                .into_any_element()
        } else {
            status_dot.into_any_element()
        };

        div()
            .pb_2p5()
            .border_b_1()
            .border_color(rgb(p.grid_line))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(status_dot)
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .font_features(tnum())
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(if is_recording {
                                rgb(p.accent)
                            } else {
                                rgb(p.text_primary)
                            })
                            .child(code),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(p.grid_line))
                            .child("/"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(p.text_secondary))
                            .child(label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .id("btn-theme-toggle")
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(5.0))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.toggle_theme(cx));
                            }))
                            .child(icon(theme_icon, 13.5, p.text_primary))
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.0))
                                    .text_color(rgb(p.text_secondary))
                                    .child(theme_label),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-refresh-devices")
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(5.0))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(!is_recording, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.refresh_devices(cx));
                                    }))
                            })
                            .child(icon(
                                ICON_REFRESH,
                                13.5,
                                if is_recording {
                                    p.text_muted
                                } else {
                                    p.text_primary
                                },
                            ))
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.0))
                                    .text_color(if is_recording {
                                        rgb(p.text_muted)
                                    } else {
                                        rgb(p.text_secondary)
                                    })
                                    .child("R"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-hide-to-tray")
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(5.0))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .on_click(|_, window, _| {
                                window.remove_window();
                            })
                            .child(icon(ICON_TRAY, 13.5, p.text_primary))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(p.text_secondary))
                                    .child("托盘"),
                            ),
                    ),
            )
    }

    fn render_transport_deck(
        &self,
        p: Palette,
        is_recording: bool,
        has_pending: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (left_key, left_caption) = if is_recording {
            ("2×ESC", "停止录音")
        } else if has_pending {
            ("ENTER", "确认保存")
        } else {
            ("ENTER", "开始录音")
        };

        div()
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_start()
                    .gap_1p5()
                    .child(keycap(p, left_key))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(p.text_secondary))
                            .child(left_caption),
                    ),
            )
            // 居中圆环凹槽 + 信号橘红物理主按键
            .child(
                div()
                    .flex_none()
                    .w(px(76.0))
                    .h(px(76.0))
                    .rounded_full()
                    .bg(rgb(p.well_bg))
                    .border_1()
                    .border_color(if is_recording {
                        rgba(p.accent_border)
                    } else {
                        rgb(p.grid_line).into()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if is_recording {
                        div()
                            .id("btn-stop-recording")
                            .w(px(60.0))
                            .h(px(60.0))
                            .rounded_full()
                            .bg(rgb(p.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .active(move |s| s.bg(rgb(p.accent_active)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.stop_recording(cx));
                            }))
                            .child(
                                div()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(3.5))
                                    .bg(rgb(0xFAF9F6)),
                            )
                    } else if has_pending {
                        div()
                            .id("btn-start-locked")
                            .w(px(60.0))
                            .h(px(60.0))
                            .rounded_full()
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(3.0))
                                    .rounded_full()
                                    .bg(rgb(p.text_muted)),
                            )
                    } else {
                        div()
                            .id("btn-start-recording")
                            .w(px(60.0))
                            .h(px(60.0))
                            .rounded_full()
                            .bg(rgb(p.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .active(move |s| s.bg(rgb(p.accent_active)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| {
                                    s.start_recording(cx);
                                });
                            }))
                            .child(
                                div()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded_full()
                                    .bg(rgb(0xFAF9F6)),
                            )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        div()
                            .w(px(6.5))
                            .h(px(6.5))
                            .rounded_full()
                            .bg(if is_recording {
                                rgb(p.accent)
                            } else if has_pending {
                                rgb(OLED_SEG_AMBER)
                            } else {
                                rgb(p.grid_line)
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(if is_recording {
                                rgb(p.accent)
                            } else {
                                rgb(p.text_secondary)
                            })
                            .child(if is_recording {
                                "点击或连按停止"
                            } else if has_pending {
                                "请先确认保存"
                            } else {
                                "点击开始录制"
                            }),
                    ),
            )
    }

    fn render_pending_save_panel(
        &self,
        p: Palette,
        res: &RecordingResult,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(6.0))
            .bg(rgb(p.panel_bg))
            .border_1()
            .border_color(rgba(p.accent_border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .bg(rgb(p.accent)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text_primary))
                                    .child("录音已完成，是否保存？"),
                            ),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .font_features(tnum())
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.accent))
                            .child("PENDING"),
                    ),
            )
            .child(
                div()
                    .font_family(FONT_MONO)
                    .font_features(tnum())
                    .text_size(px(12.0))
                    .text_color(rgb(p.text_secondary))
                    .child(format!(
                        "{} ({:.1}s)  ·  {}  ·  {}",
                        format_hms(res.duration_secs),
                        res.duration_secs,
                        format_size(res.file_size_bytes),
                        format_code(res.format)
                    )),
            )
            .when(!res.warnings.is_empty(), |el| {
                el.child(render_warning_strip(p, &res.warnings))
            })
            .child(
                div()
                    .pt_1()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-confirm-save")
                            .flex_1()
                            .h(px(36.0))
                            .px_3p5()
                            .rounded(px(5.0))
                            .bg(rgb(p.action_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.action_hover)))
                            .active(move |s| s.bg(rgb(p.action_active)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.confirm_save_pending(cx));
                            }))
                            .child(icon(ICON_CHECK, 14.0, p.action_fg))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.action_fg))
                                    .child("保存录音"),
                            )
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.5))
                                    .text_color(rgb(p.action_fg_muted))
                                    .child("ENTER"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-discard-recording")
                            .h(px(36.0))
                            .px_3p5()
                            .rounded(px(5.0))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(rgba(p.accent_tint))
                                    .border_color(rgba(p.accent_border))
                            })
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.discard_pending(cx));
                            }))
                            .child(icon(ICON_TRASH, 14.0, p.text_secondary))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(p.text_secondary))
                                    .child("不保存"),
                            ),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_routing_matrix(
        &self,
        p: Palette,
        is_recording: bool,
        format: OutputFormat,
        mic_available: bool,
        include_mic: bool,
        meeting_reminder_enabled: bool,
        output_name: &str,
        input_name: &str,
        outputs: &[crate::audio::AudioDeviceInfo],
        inputs: &[crate::audio::AudioDeviceInfo],
        selected_output_id: Option<&str>,
        selected_input_id: Option<&str>,
        recordings_dir: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .rounded(px(6.0))
            .bg(rgb(p.panel_bg))
            .border_1()
            .border_color(rgb(p.grid_line))
            // 仅录音锁定时显示精简锁定条，常态直接进入行网格减少视觉噪音
            .when(is_recording, |el| {
                el.child(
                    div()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(p.grid_line))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(p.text_secondary))
                                .child("音频路由与输出设置"),
                        )
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.accent))
                                .child("LOCKED"),
                        ),
                )
            })
            // 行 1：系统输出设备
            .child(self.render_output_row(
                p,
                is_recording,
                output_name,
                outputs,
                selected_output_id,
                cx,
            ))
            // 行 2：麦克风与硬件拨动开关
            .child(self.render_input_row(
                p,
                is_recording,
                mic_available,
                include_mic,
                input_name,
                inputs,
                selected_input_id,
                cx,
            ))
            // 行 3：输出格式分段开关
            .child(self.render_format_row(p, format, is_recording, cx))
            // 行 4：会议自动提醒开关
            .child(self.render_meeting_reminder_row(p, meeting_reminder_enabled, cx))
            // 行 5：保存目录
            .child(render_save_dir_row(p, recordings_dir))
    }

    fn render_output_row(
        &self,
        p: Palette,
        is_recording: bool,
        current_name: &str,
        outputs: &[crate::audio::AudioDeviceInfo],
        selected_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let can_expand = !is_recording && outputs.len() > 1;

        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2p5()
                    .child(
                        div()
                            .w(px(84.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(icon(ICON_SPEAKER, 14.0, p.text_secondary))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(p.text_secondary))
                                    .child("系统输出"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-output-picker")
                            .flex_1()
                            .min_w_0()
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(5.0))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(if self.show_output_picker && can_expand {
                                rgb(p.text_primary)
                            } else {
                                rgb(p.grid_line)
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .when(can_expand, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.border_color(rgb(p.text_secondary)))
                                    .active(move |s| s.bg(rgb(p.panel_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_output_picker = !this.show_output_picker;
                                        this.show_input_picker = false;
                                        cx.notify();
                                    }))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(if is_recording {
                                        rgb(p.text_secondary)
                                    } else {
                                        rgb(p.text_primary)
                                    })
                                    .child(current_name.to_string()),
                            )
                            .when(can_expand, |el| {
                                el.child(icon(
                                    if self.show_output_picker {
                                        ICON_CHEVRON_UP
                                    } else {
                                        ICON_CHEVRON_DOWN
                                    },
                                    13.0,
                                    p.text_secondary,
                                ))
                            }),
                    ),
            )
            .when(self.show_output_picker && can_expand, |el| {
                el.child(self.render_device_list(p, outputs, selected_id, true, cx))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_input_row(
        &self,
        p: Palette,
        is_recording: bool,
        has_inputs: bool,
        include_mic: bool,
        current_name: &str,
        inputs: &[crate::audio::AudioDeviceInfo],
        selected_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mic_on = include_mic && has_inputs;
        let can_expand = !is_recording && mic_on && inputs.len() > 1;

        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2p5()
                    .child(
                        div()
                            .w(px(84.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(icon(
                                if mic_on { ICON_MIC } else { ICON_MIC_OFF },
                                14.0,
                                if mic_on {
                                    p.text_primary
                                } else {
                                    p.text_muted
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(p.text_secondary))
                                    .child("麦克风"),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("btn-input-picker")
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(30.0))
                                    .px_2p5()
                                    .rounded(px(5.0))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(if self.show_input_picker && can_expand {
                                        rgb(p.text_primary)
                                    } else {
                                        rgb(p.grid_line)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1p5()
                                    .when(can_expand, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.border_color(rgb(p.text_secondary)))
                                            .active(move |s| s.bg(rgb(p.panel_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.show_input_picker = !this.show_input_picker;
                                                this.show_output_picker = false;
                                                cx.notify();
                                            }))
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .text_color(if mic_on && !is_recording {
                                                rgb(p.text_primary)
                                            } else {
                                                rgb(p.text_muted)
                                            })
                                            .child(current_name.to_string()),
                                    )
                                    .when(can_expand, |el| {
                                        el.child(icon(
                                            if self.show_input_picker {
                                                ICON_CHEVRON_UP
                                            } else {
                                                ICON_CHEVRON_DOWN
                                            },
                                            13.0,
                                            p.text_secondary,
                                        ))
                                    }),
                            )
                            .child(hardware_toggle(
                                p,
                                "btn-toggle-mic",
                                mic_on,
                                !is_recording && has_inputs,
                                cx.listener(|this, _, _, cx| {
                                    this.show_input_picker = false;
                                    this.store.update(cx, |s, cx| s.toggle_include_mic(cx));
                                }),
                            )),
                    ),
            )
            .when(self.show_input_picker && can_expand, |el| {
                el.child(self.render_device_list(p, inputs, selected_id, false, cx))
            })
    }

    fn render_format_row(
        &self,
        p: Palette,
        format: OutputFormat,
        is_recording: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2p5()
            .child(
                div()
                    .w(px(84.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(icon(ICON_SLIDERS, 14.0, p.text_secondary))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(p.text_secondary))
                            .child("输出格式"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .p(px(2.0))
                    .gap(px(2.0))
                    .rounded(px(5.0))
                    .bg(rgb(p.chassis_bg))
                    .border_1()
                    .border_color(rgb(p.grid_line))
                    .child(format_segment(
                        p,
                        "fmt-mp3",
                        "MP3 · 48K",
                        format == OutputFormat::Mp3,
                        is_recording,
                        cx.listener(|this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.set_format(OutputFormat::Mp3, cx));
                        }),
                    ))
                    .child(format_segment(
                        p,
                        "fmt-wav",
                        "WAV · 16K",
                        format == OutputFormat::Wav,
                        is_recording,
                        cx.listener(|this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.set_format(OutputFormat::Wav, cx));
                        }),
                    )),
            )
    }

    fn render_meeting_reminder_row(
        &self,
        p: Palette,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2p5()
            .child(
                div()
                    .w(px(84.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(icon(
                        if enabled { ICON_BELL } else { ICON_BELL_OFF },
                        14.0,
                        if enabled {
                            p.text_primary
                        } else {
                            p.text_muted
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(p.text_secondary))
                            .child("会议提醒"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(if enabled {
                                rgb(p.text_secondary)
                            } else {
                                rgb(p.text_muted)
                            })
                            .child(if enabled {
                                "Zoom / Teams / 腾讯会议自动弹窗"
                            } else {
                                "已暂停自动检测会议"
                            }),
                    )
                    .child(hardware_toggle(
                        p,
                        "btn-toggle-meeting-reminder",
                        enabled,
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.toggle_meeting_reminder(cx));
                        }),
                    )),
            )
    }

    fn render_device_list(
        &self,
        p: Palette,
        list: &[crate::audio::AudioDeviceInfo],
        selected_id: Option<&str>,
        is_output: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .bg(rgb(p.chassis_bg))
            .px_2()
            .py_1p5()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(list.iter().enumerate().map(|(idx, dev)| {
                let is_selected = selected_id == Some(dev.id.as_str());
                let dev_id = dev.id.clone();
                div()
                    .id(SharedString::from(format!(
                        "{}-dev-{}",
                        if is_output { "out" } else { "in" },
                        idx
                    )))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .bg(if is_selected {
                        rgb(p.panel_bg)
                    } else {
                        rgb(p.chassis_bg)
                    })
                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                    .active(move |s| s.bg(rgb(p.well_bg)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let id_clone = dev_id.clone();
                        this.store.update(cx, |s, cx| {
                            if is_output {
                                s.select_output(id_clone, cx);
                            } else {
                                s.select_input(id_clone, cx);
                            }
                        });
                        if is_output {
                            this.show_output_picker = false;
                        } else {
                            this.show_input_picker = false;
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(if is_selected {
                                icon(ICON_CHECK, 12.5, p.accent).into_any_element()
                            } else {
                                div().w(px(12.5)).h(px(12.5)).flex_none().into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(if is_selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(rgb(p.text_primary))
                                    .child(dev.name.clone()),
                            ),
                    )
                    .when(dev.is_default, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .font_family(FONT_MONO)
                                .text_size(px(10.5))
                                .text_color(rgb(p.text_muted))
                                .child("DEF"),
                        )
                    })
            }))
    }

    fn render_saved_panel(
        &self,
        p: Palette,
        res: &RecordingResult,
        copied_to_clipboard: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let file_name = res
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("recording")
            .to_string();
        let path_for_explore = res.path.clone();

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(6.0))
            .bg(rgb(p.panel_bg))
            .border_1()
            .border_color(rgb(p.grid_line))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(icon(ICON_CHECK, 14.0, p.text_primary))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .font_family(FONT_MONO)
                                    .font_features(tnum())
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text_primary))
                                    .child(file_name),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.0))
                            .text_color(rgb(p.text_secondary))
                            .child(if copied_to_clipboard {
                                "路径已复制"
                            } else {
                                "已保存"
                            }),
                    ),
            )
            .child(
                div()
                    .font_family(FONT_MONO)
                    .font_features(tnum())
                    .text_size(px(12.0))
                    .text_color(rgb(p.text_secondary))
                    .child(format!(
                        "{} ({:.1}s)  ·  {}  ·  {}",
                        format_hms(res.duration_secs),
                        res.duration_secs,
                        format_size(res.file_size_bytes),
                        format_code(res.format)
                    )),
            )
            .when(!res.warnings.is_empty(), |el| {
                el.child(render_warning_strip(p, &res.warnings))
            })
            .child(
                div()
                    .pt_1()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-reveal-file")
                            .flex_1()
                            .h(px(36.0))
                            .px_3()
                            .rounded(px(5.0))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .on_click(move |_, _, _| {
                                let _ = open_and_select_file(&path_for_explore);
                            })
                            .child(icon(ICON_FOLDER, 13.5, p.text_primary))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(p.text_primary))
                                    .child("打开所在目录并选中"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-copy-path")
                            .h(px(36.0))
                            .px_3p5()
                            .rounded(px(5.0))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.copy_saved_path(cx));
                            }))
                            .child(icon(
                                if copied_to_clipboard {
                                    ICON_CHECK
                                } else {
                                    ICON_COPY
                                },
                                13.5,
                                p.text_primary,
                            ))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(p.text_primary))
                                    .child("复制路径"),
                            ),
                    ),
            )
    }
}

// ============================================================================
// OLED 遥测视窗、LED 电平表与工业小组件
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn render_oled_viewport(
    p: Palette,
    is_recording: bool,
    has_pending: bool,
    format: OutputFormat,
    mic_active: bool,
    elapsed_secs: f64,
    live_bytes: u64,
    sys_meter: MeterBallistics,
    mic_meter: MeterBallistics,
    waveform: &[f32],
) -> impl IntoElement {
    let right_readout = if is_recording {
        format!("~{}", format_size(live_bytes))
    } else if has_pending {
        format_size(live_bytes)
    } else if mic_active {
        "SYS + MIC".to_string()
    } else {
        "SYS ONLY".to_string()
    };

    let oled_dot = div()
        .w(px(6.0))
        .h(px(6.0))
        .rounded_full()
        .bg(if is_recording {
            rgb(OLED_ACCENT)
        } else if has_pending {
            rgb(OLED_SEG_AMBER)
        } else {
            rgb(OLED_SEG_OFF)
        });
    let oled_dot = if is_recording {
        oled_dot
            .with_animation(
                "oled-rec-led-pulse",
                recording_pulse_animation(),
                |el, alpha| el.opacity(alpha),
            )
            .into_any_element()
    } else {
        oled_dot.into_any_element()
    };

    div()
        .p_3p5()
        .rounded(px(7.0))
        .bg(rgb(p.oled_bg))
        .border_1()
        .border_color(if is_recording {
            rgba(p.accent_border)
        } else {
            rgb(p.oled_border).into()
        })
        .flex()
        .flex_col()
        .gap_2p5()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(oled_dot)
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .font_features(tnum())
                                .text_size(px(11.0))
                                .text_color(rgb(OLED_TEXT_MUTED))
                                .child(format_code(format)),
                        ),
                )
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .font_features(tnum())
                        .text_size(px(11.0))
                        .text_color(if is_recording {
                            rgb(OLED_TEXT_BRIGHT)
                        } else {
                            rgb(OLED_TEXT_MUTED)
                        })
                        .child(right_readout),
                ),
        )
        .child(
            div()
                .py_0p5()
                .flex()
                .justify_center()
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .font_features(tnum())
                        .text_size(px(42.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_recording {
                            rgb(OLED_TEXT_BRIGHT)
                        } else {
                            rgb(OLED_TEXT_STANDBY)
                        })
                        .child(format_hms(elapsed_secs)),
                ),
        )
        .child(render_oled_waveform(waveform, is_recording))
        .child(
            div()
                .pt_2()
                .border_t_1()
                .border_color(rgb(OLED_HAIRLINE))
                .flex()
                .flex_col()
                .gap_2()
                .child(render_led_meter_row("SYS", sys_meter, is_recording, true))
                .child(render_led_meter_row(
                    "MIC",
                    if mic_active {
                        mic_meter
                    } else {
                        MeterBallistics::default()
                    },
                    is_recording && mic_active,
                    mic_active,
                )),
        )
}

fn render_oled_waveform(bars: &[f32], is_recording: bool) -> impl IntoElement {
    div()
        .relative()
        .h(px(50.0))
        .w_full()
        .flex()
        .items_center()
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(24.5))
                .h(px(1.0))
                .bg(rgb(OLED_HAIRLINE)),
        )
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(2.0))
                .children(bars.iter().map(|&amp| {
                    let clamped = amp.clamp(0.0, 1.0);
                    let height = if is_recording {
                        3.0 + clamped * 43.0
                    } else {
                        3.0
                    };
                    let color = if !is_recording || clamped <= 0.03 {
                        OLED_WAVE_IDLE
                    } else if clamped > 0.65 {
                        OLED_ACCENT
                    } else {
                        OLED_WAVE_ACTIVE
                    };
                    div()
                        .flex_1()
                        .h(px(height))
                        .rounded(px(1.0))
                        .bg(rgb(color))
                })),
        )
}

fn render_led_meter_row(
    tag: &'static str,
    meter: MeterBallistics,
    active: bool,
    enabled: bool,
) -> impl IntoElement {
    let clamped = meter.display.clamp(0.0, 1.0);
    let peak = meter.peak.clamp(0.0, 1.0);
    let pct = (clamped * 100.0).round() as u32;
    let lit_count = if active && clamped > 0.01 {
        ((clamped * METER_SEGMENTS as f32).ceil() as usize).clamp(1, METER_SEGMENTS)
    } else {
        0
    };
    let peak_idx = if active && peak > 0.04 {
        Some(((peak * METER_SEGMENTS as f32).ceil() as usize).clamp(1, METER_SEGMENTS) - 1)
    } else {
        None
    };

    let readout = if !enabled {
        "OFF".to_string()
    } else if active {
        format!("{pct:>2}%")
    } else {
        "--".to_string()
    };

    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(32.0))
                .flex_none()
                .font_family(FONT_MONO)
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active {
                    rgb(OLED_TEXT_BRIGHT)
                } else {
                    rgb(OLED_TEXT_MUTED)
                })
                .child(tag),
        )
        .child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(2.0))
                .children((0..METER_SEGMENTS).map(|idx| {
                    let is_peak_hold = peak_idx == Some(idx) && idx >= lit_count;
                    let is_lit = idx < lit_count || is_peak_hold;
                    let ratio = (idx + 1) as f32 / METER_SEGMENTS as f32;
                    let color = if !is_lit {
                        OLED_SEG_OFF
                    } else if ratio > 0.95 {
                        OLED_ACCENT
                    } else if ratio > 0.80 {
                        OLED_SEG_AMBER
                    } else if is_peak_hold {
                        OLED_TEXT_BRIGHT
                    } else {
                        OLED_SEG_NOMINAL
                    };
                    div()
                        .flex_1()
                        .h(px(8.0))
                        .rounded(px(1.0))
                        .bg(rgb(color))
                })),
        )
        .child(
            div()
                .w(px(34.0))
                .flex_none()
                .flex()
                .justify_end()
                .font_family(FONT_MONO)
                .font_features(tnum())
                .text_size(px(11.0))
                .text_color(if active && pct > 95 {
                    rgb(OLED_ACCENT)
                } else if active {
                    rgb(OLED_TEXT_STANDBY)
                } else {
                    rgb(OLED_TEXT_MUTED)
                })
                .child(readout),
        )
}

fn hardware_toggle(
    p: Palette,
    id: &'static str,
    on: bool,
    interactive: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let track_off = rgb(p.toggle_off);
    let track_on = rgb(p.toggle_on);
    let thumb_color = rgb(p.toggle_thumb);
    let spring_id = SharedString::from(format!("{id}-spring"));

    div()
        .id(id)
        .flex_none()
        .w(px(36.0))
        .h(px(20.0))
        .rounded_full()
        .when(interactive, |el| {
            el.cursor_pointer()
                .hover(move |s| s.opacity(0.88))
                .active(move |s| s.opacity(0.75))
                .on_click(on_click)
        })
        .child(
            div()
                .size_full()
                .px(px(3.0))
                .rounded_full()
                .flex()
                .items_center()
                .with_spring(
                    spring_id,
                    SpringAnimation::new(SpringConfig::new(560.0, 38.0, 1.0)).to(on),
                    move |el, phase| {
                        let offset = phase.interpolate_clamped(0.0_f32, 16.0_f32);
                        let bg = phase.interpolate_clamped(track_off, track_on);
                        el.bg(bg).child(
                            div()
                                .ml(px(offset))
                                .w(px(14.0))
                                .h(px(14.0))
                                .rounded_full()
                                .bg(thumb_color),
                        )
                    },
                ),
        )
}

fn render_esc_countdown_bar(p: Palette, remaining_secs: f32) -> impl IntoElement {
    let ratio = (remaining_secs / ESC_DOUBLE_PRESS_WINDOW_SECS).clamp(0.0, 1.0);
    div()
        .rounded(px(5.0))
        .overflow_hidden()
        .bg(rgba(p.accent_tint))
        .border_1()
        .border_color(rgba(p.accent_border))
        .flex()
        .flex_col()
        .child(
            div()
                .px_3()
                .py_1p5()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(keycap(p, "ESC"))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(rgb(p.text_primary))
                                .child("再按一次 Esc 停止录音"),
                        ),
                )
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .font_features(tnum())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(p.accent))
                        .child(format!("{remaining_secs:.1}s")),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(2.5))
                .bg(rgb(p.panel_bg))
                .child(div().h_full().w(gpui::relative(ratio)).bg(rgb(p.accent))),
        )
}

fn render_save_dir_row(p: Palette, recordings_dir: &std::path::Path) -> impl IntoElement {
    let dir_to_open = recordings_dir.to_path_buf();
    div()
        .border_t_1()
        .border_color(rgb(p.grid_line))
        .px_3()
        .py_2()
        .flex()
        .items_center()
        .justify_between()
        .gap_2p5()
        .child(
            div()
                .w(px(84.0))
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .child(icon(ICON_FOLDER, 14.0, p.text_secondary))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(rgb(p.text_secondary))
                        .child("保存目录"),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .truncate()
                        .font_family(FONT_MONO)
                        .text_size(px(11.5))
                        .text_color(rgb(p.text_muted))
                        .child(recordings_dir.to_string_lossy().into_owned()),
                )
                .child(
                    div()
                        .id("btn-open-folder")
                        .flex_none()
                        .h(px(30.0))
                        .px_2p5()
                        .rounded(px(5.0))
                        .bg(rgb(p.chassis_bg))
                        .border_1()
                        .border_color(rgb(p.grid_line))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(p.panel_hover)))
                        .active(move |s| s.bg(rgb(p.well_bg)))
                        .on_click(move |_, _, _| {
                            let _ = open_folder(&dir_to_open);
                        })
                        .child(icon(ICON_EXTERNAL, 12.5, p.text_primary))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(p.text_primary))
                                .child("打开"),
                        ),
                ),
        )
}

fn format_segment(
    p: Palette,
    id: &'static str,
    label: &'static str,
    selected: bool,
    locked: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .py_1p5()
        .rounded(px(4.0))
        .bg(if selected {
            rgb(p.action_bg)
        } else {
            rgb(p.chassis_bg)
        })
        .font_family(FONT_MONO)
        .font_features(tnum())
        .text_size(px(11.5))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if selected {
            rgb(p.action_fg)
        } else {
            rgb(p.text_secondary)
        })
        .when(!locked, |el| {
            el.cursor_pointer()
                .hover(move |s| {
                    if selected {
                        s.bg(rgb(p.action_hover))
                    } else {
                        s.bg(rgb(p.panel_hover))
                    }
                })
                .active(move |s| {
                    if selected {
                        s.bg(rgb(p.action_active))
                    } else {
                        s.bg(rgb(p.well_bg))
                    }
                })
                .on_click(on_click)
        })
        .child(label)
}

fn keycap(p: Palette, label: &'static str) -> impl IntoElement {
    div()
        .px_1p5()
        .py(px(2.0))
        .rounded(px(4.0))
        .bg(rgb(p.keycap_bg))
        .border_1()
        .border_color(rgb(p.keycap_border))
        .font_family(FONT_MONO)
        .font_features(tnum())
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.text_primary))
        .child(label)
}

fn render_warning_strip(p: Palette, warnings: &[String]) -> impl IntoElement {
    div()
        .px_3()
        .py_2()
        .rounded(px(5.0))
        .bg(rgb(p.warn_bg))
        .border_1()
        .border_color(rgb(p.warn_border))
        .flex()
        .flex_col()
        .gap_1()
        .children(warnings.iter().map(|w| {
            div()
                .text_size(px(12.5))
                .text_color(rgb(p.warn_fg))
                .child(format!("提示：{w}"))
        }))
}

fn render_chassis_footer(p: Palette) -> impl IntoElement {
    div()
        .pt_0p5()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(10.0))
                .text_color(rgb(p.text_muted))
                .child("WIN AUDIO RECORDER · WASAPI"),
        )
        .child(
            div()
                .font_family(FONT_MONO)
                .font_features(tnum())
                .text_size(px(10.5))
                .text_color(rgb(p.text_muted))
                .child(format!("v{APP_VERSION}")),
        )
}

pub(crate) fn format_code(fmt: OutputFormat) -> &'static str {
    match fmt {
        OutputFormat::Mp3 => "MP3 · 48K",
        OutputFormat::Wav => "WAV · 16K",
    }
}

// ============================================================================
// 窗口高度自适应引擎
// ============================================================================

fn compute_auto_window_height(content_height: f32, max_height: f32) -> f32 {
    let ceiling = max_height.max(MIN_WINDOW_HEIGHT);
    content_height.ceil().clamp(MIN_WINDOW_HEIGHT, ceiling)
}

/// 仅当内容实际高度变化时才同步窗口高度，避免与用户手动拖拽冲突或受 DPI 取整抖动循环触发。
fn next_auto_resize_height(
    last_auto_height: &Cell<Option<f32>>,
    desired_height: f32,
    viewport_height: f32,
) -> Option<f32> {
    let content_changed = last_auto_height
        .get()
        .is_none_or(|prev| (prev - desired_height).abs() >= AUTO_RESIZE_EPSILON);
    if !content_changed {
        return None;
    }
    last_auto_height.set(Some(desired_height));
    if (viewport_height - desired_height).abs() >= VIEWPORT_SYNC_EPSILON {
        Some(desired_height)
    } else {
        None
    }
}

fn sync_window_height_to_content(
    last_auto_height: &Cell<Option<f32>>,
    bounds: &[Bounds<Pixels>],
    window: &mut Window,
    cx: &mut gpui::App,
) {
    if window.is_maximized() || window.is_fullscreen() {
        return;
    }
    let Some(content_bounds) = bounds.first() else {
        return;
    };
    let content_height = f32::from(content_bounds.size.height);
    if !content_height.is_finite() || content_height <= 0.0 {
        return;
    }

    let max_height = window
        .display(cx)
        .map(|d| f32::from(d.visible_bounds().size.height) - SCREEN_CHROME_MARGIN)
        .unwrap_or(820.0);
    let desired_height = compute_auto_window_height(content_height, max_height);
    let viewport = window.viewport_size();
    let viewport_height = f32::from(viewport.height);

    if let Some(target_height) =
        next_auto_resize_height(last_auto_height, desired_height, viewport_height)
    {
        let target_size = size(viewport.width, px(target_height));
        window.defer(cx, move |window, _cx| {
            window.resize(target_size);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_auto_window_height_clamps_and_ceils() {
        assert_eq!(compute_auto_window_height(541.2, 900.0), 542.0);
        assert_eq!(compute_auto_window_height(200.0, 900.0), MIN_WINDOW_HEIGHT);
        assert_eq!(compute_auto_window_height(1200.0, 760.0), 760.0);
        assert_eq!(compute_auto_window_height(500.0, 200.0), MIN_WINDOW_HEIGHT);
    }

    #[test]
    fn test_auto_resize_respects_manual_resize_and_content_changes() {
        let last = Cell::new(None);
        assert_eq!(next_auto_resize_height(&last, 548.0, 660.0), Some(548.0));
        assert_eq!(next_auto_resize_height(&last, 548.0, 700.0), None);
        assert_eq!(next_auto_resize_height(&last, 642.0, 548.0), Some(642.0));
        assert_eq!(next_auto_resize_height(&last, 548.0, 642.0), Some(548.0));
        assert_eq!(next_auto_resize_height(&last, 549.0, 548.0), None);
    }

    #[test]
    fn test_embedded_svg_assets_and_theme_toggle() {
        let assets = EmbeddedAssets;
        let listed = assets.list("icons").unwrap();
        assert_eq!(listed.len(), EMBEDDED_ICONS.len());
        for (path, _) in EMBEDDED_ICONS {
            let data = assets.load(path).unwrap().expect("icon bytes missing");
            let text = std::str::from_utf8(&data).unwrap();
            assert!(text.starts_with("<svg ") && text.ends_with("</svg>"));
        }
        assert!(assets.load("icons/nonexistent.svg").unwrap().is_none());

        assert_eq!(ThemeMode::Field.toggle(), ThemeMode::Obsidian);
        assert_eq!(ThemeMode::Obsidian.toggle(), ThemeMode::Field);
        assert_eq!(Palette::for_theme(ThemeMode::Field).chassis_bg, 0xECEBE6);
        assert_eq!(Palette::for_theme(ThemeMode::Obsidian).chassis_bg, 0x16171A);
        assert_eq!(Palette::for_theme(ThemeMode::Field).accent, 0xFF4D00);
    }

    #[test]
    fn test_meter_ballistics_fast_attack_slow_release_and_peak_hold() {
        let mut m = MeterBallistics::default();
        // 快起：50ms 内应快速逼近峰值并锁住 peak
        m.update(0.9, 0.05);
        assert!(m.display > 0.75);
        assert!((m.peak - m.display).abs() < 1e-5);

        let held_peak = m.peak;
        // 信号瞬间回落 0.0，100ms 后显示值缓慢下降，但 peak 处于 650ms 保持期内不动
        m.update(0.0, 0.1);
        assert!(m.display < held_peak && m.display > 0.4);
        assert!((m.peak - held_peak).abs() < 1e-5);

        // 超过保持期后 peak 开始回落
        for _ in 0..8 {
            m.update(0.0, 0.1);
        }
        assert!(m.peak < held_peak);

        m.reset();
        assert_eq!(m.display, 0.0);
        assert_eq!(m.peak, 0.0);
    }
}
