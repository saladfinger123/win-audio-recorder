use crate::audio::{
    ActiveRecording, CAPTURE_RATE, DeviceSnapshot, OutputFormat, RecordingConfig, RecordingResult,
    WAVEFORM_BARS, enumerate_devices,
};
use crate::platform::{
    DoubleEscDetector, format_hms, format_size, get_recordings_dir, move_file_safe,
    next_output_path, next_temp_recording_path, open_and_select_file, open_folder,
};
use gpui::{
    AssetSource, Bounds, ClipboardItem, Context, FocusHandle, FontFeatures, FontWeight,
    KeyDownEvent, Pixels, Render, SharedString, Task, Window, div, prelude::*, px, rgb, rgba, size,
    svg,
};
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

pub const DEFAULT_WINDOW_WIDTH: f32 = 440.0;
pub const INITIAL_WINDOW_HEIGHT: f32 = 556.0;
pub const MIN_WINDOW_WIDTH: f32 = 390.0;
pub const MIN_WINDOW_HEIGHT: f32 = 360.0;

const SCREEN_CHROME_MARGIN: f32 = 72.0;
const AUTO_RESIZE_EPSILON: f32 = 1.0;
const VIEWPORT_SYNC_EPSILON: f32 = 2.0;
const METER_SEGMENTS: usize = 24;

const FONT_UI: &str = "Microsoft YaHei UI";
const FONT_MONO: &str = "Cascadia Mono";

static TABULAR_NUMS: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".to_string(), 1)])));

fn tnum() -> FontFeatures {
    TABULAR_NUMS.clone()
}

// ============================================================================
// 内置纯内存线性 SVG 图标资源（零外部依赖）
// ============================================================================

const ICON_SPEAKER: &str = "icons/speaker.svg";
const ICON_MIC: &str = "icons/mic.svg";
const ICON_MIC_OFF: &str = "icons/mic-off.svg";
const ICON_REFRESH: &str = "icons/refresh.svg";
const ICON_FOLDER: &str = "icons/folder.svg";
const ICON_COPY: &str = "icons/copy.svg";
const ICON_CHEVRON_DOWN: &str = "icons/chevron-down.svg";
const ICON_CHEVRON_UP: &str = "icons/chevron-up.svg";
const ICON_CHECK: &str = "icons/check.svg";
const ICON_TRASH: &str = "icons/trash.svg";
const ICON_SUN: &str = "icons/sun.svg";
const ICON_MOON: &str = "icons/moon.svg";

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
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M4.2 6.2L8 10L11.8 6.2"/></svg>"##,
    ),
    (
        ICON_CHEVRON_UP,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M4.2 9.8L8 6L11.8 9.8"/></svg>"##,
    ),
    (
        ICON_CHECK,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3.2 8.4L6.4 11.6L12.8 4.6"/></svg>"##,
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

fn icon(path: &'static str, sz: f32, color_hex: u32) -> impl IntoElement {
    svg()
        .path(path)
        .size(px(sz))
        .flex_none()
        .text_color(rgb(color_hex))
}

// ============================================================================
// Teenage Engineering（Field 拉丝铝 / Obsidian 炭黑）双色板 Token
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeMode {
    Field,
    Obsidian,
}

impl ThemeMode {
    fn toggle(self) -> Self {
        match self {
            Self::Field => Self::Obsidian,
            Self::Obsidian => Self::Field,
        }
    }

    fn palette(self) -> Palette {
        match self {
            Self::Field => Palette {
                chassis_bg: 0xECEBE6,
                panel_bg: 0xE2E1DB,
                panel_hover: 0xD7D6CF,
                well_bg: 0xDCDAD3,
                oled_bg: 0x141518,
                oled_border: 0x2A2D34,
                grid_line: 0xCFCFC8,
                text_primary: 0x18181B,
                text_secondary: 0x6E6E73,
                text_muted: 0x8E8E93,
                keycap_bg: 0xF5F4F0,
                keycap_border: 0xC6C5BD,
                accent: 0xFF4D00,
                accent_hover: 0xE64500,
                accent_tint: 0xFF4D001A,
                accent_border: 0xFF4D0066,
                action_bg: 0x18181B,
                action_hover: 0x2C2C31,
                action_fg: 0xF5F4F0,
                toggle_on: 0x18181B,
                toggle_off: 0xC6C5BD,
                toggle_thumb: 0xF5F4F0,
                warn_bg: 0xE7E2D4,
                warn_border: 0xC4AA6D,
                warn_fg: 0x694D14,
                err_bg: 0xF1E1DA,
                err_border: 0xFF4D0066,
                err_fg: 0x9C2D00,
            },
            Self::Obsidian => Palette {
                chassis_bg: 0x16171A,
                panel_bg: 0x1E2025,
                panel_hover: 0x272A31,
                well_bg: 0x101114,
                oled_bg: 0x0E0F12,
                oled_border: 0x24272F,
                grid_line: 0x2B2E36,
                text_primary: 0xF2F2F0,
                text_secondary: 0x8C9099,
                text_muted: 0x60646E,
                keycap_bg: 0x23262D,
                keycap_border: 0x353944,
                accent: 0xFF4D00,
                accent_hover: 0xE64500,
                accent_tint: 0xFF4D0024,
                accent_border: 0xFF4D0077,
                action_bg: 0xF2F2F0,
                action_hover: 0xDDDDD8,
                action_fg: 0x141518,
                toggle_on: 0xF2F2F0,
                toggle_off: 0x333640,
                toggle_thumb: 0x16171A,
                warn_bg: 0x242017,
                warn_border: 0x7A5E29,
                warn_fg: 0xE2BF78,
                err_bg: 0x291814,
                err_border: 0xFF4D0077,
                err_fg: 0xFF9B73,
            },
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    chassis_bg: u32,
    panel_bg: u32,
    panel_hover: u32,
    well_bg: u32,
    oled_bg: u32,
    oled_border: u32,
    grid_line: u32,
    text_primary: u32,
    text_secondary: u32,
    text_muted: u32,
    keycap_bg: u32,
    keycap_border: u32,
    accent: u32,
    accent_hover: u32,
    accent_tint: u32,
    accent_border: u32,
    action_bg: u32,
    action_hover: u32,
    action_fg: u32,
    toggle_on: u32,
    toggle_off: u32,
    toggle_thumb: u32,
    warn_bg: u32,
    warn_border: u32,
    warn_fg: u32,
    err_bg: u32,
    err_border: u32,
    err_fg: u32,
}

// OLED 内部恒定高对比度读数色板
const OLED_TEXT_BRIGHT: u32 = 0xF3F3F0;
const OLED_TEXT_STANDBY: u32 = 0xD2D4DA;
const OLED_TEXT_MUTED: u32 = 0x7B808C;
const OLED_HAIRLINE: u32 = 0x22252D;
const OLED_WAVE_IDLE: u32 = 0x272B34;
const OLED_WAVE_ACTIVE: u32 = 0xEAEAE6;
const OLED_SEG_OFF: u32 = 0x22252D;
const OLED_SEG_NOMINAL: u32 = 0xA3C4AE;
const OLED_SEG_AMBER: u32 = 0xF59E0B;
const OLED_ACCENT: u32 = 0xFF4D00;

// ============================================================================
// 视图状态与交互逻辑
// ============================================================================

pub struct RecorderView {
    pub focus_handle: FocusHandle,
    theme: ThemeMode,
    devices: DeviceSnapshot,
    selected_output_id: Option<String>,
    selected_input_id: Option<String>,
    include_mic: bool,
    format: OutputFormat,
    active: Option<ActiveRecording>,
    pending_save: Option<RecordingResult>,
    last_result: Option<RecordingResult>,
    copied_to_clipboard: bool,
    error_message: Option<String>,
    esc_detector: DoubleEscDetector,
    show_output_picker: bool,
    show_input_picker: bool,
    last_auto_height: Rc<Cell<Option<f32>>>,
    _poll_task: Option<Task<()>>,
}

impl RecorderView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            focus_handle: cx.focus_handle(),
            theme: ThemeMode::Field,
            devices: DeviceSnapshot::default(),
            selected_output_id: None,
            selected_input_id: None,
            include_mic: true,
            format: OutputFormat::Mp3,
            active: None,
            pending_save: None,
            last_result: None,
            copied_to_clipboard: false,
            error_message: None,
            esc_detector: DoubleEscDetector::new(2.0),
            show_output_picker: false,
            show_input_picker: false,
            last_auto_height: Rc::new(Cell::new(None)),
            _poll_task: None,
        };
        view.refresh_devices_inner();
        view
    }

    fn refresh_devices_inner(&mut self) {
        match enumerate_devices() {
            Ok(snapshot) => {
                let output_valid = self
                    .selected_output_id
                    .as_ref()
                    .is_some_and(|id| snapshot.outputs.iter().any(|d| &d.id == id));
                if !output_valid {
                    self.selected_output_id = snapshot
                        .default_output_id
                        .clone()
                        .or_else(|| snapshot.outputs.first().map(|d| d.id.clone()));
                }

                let input_valid = self
                    .selected_input_id
                    .as_ref()
                    .is_some_and(|id| snapshot.inputs.iter().any(|d| &d.id == id));
                if !input_valid {
                    self.selected_input_id = snapshot
                        .default_input_id
                        .clone()
                        .or_else(|| snapshot.inputs.first().map(|d| d.id.clone()));
                }

                self.devices = snapshot;
                self.error_message = None;
            }
            Err(err) => {
                self.error_message = Some(format!("检测音频设备失败：{err}"));
            }
        }
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        self.refresh_devices_inner();
        cx.notify();
    }

    fn start_recording(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || self.pending_save.is_some() {
            return;
        }
        if self.devices.outputs.is_empty() {
            self.refresh_devices_inner();
        }
        if self.devices.outputs.is_empty() {
            self.error_message =
                Some("未检测到可用的系统音频输出设备，无法启动 Loopback 采集。".to_string());
            cx.notify();
            return;
        }

        let temp_path = match next_temp_recording_path(self.format.ext()) {
            Ok(p) => p,
            Err(err) => {
                self.error_message = Some(format!("创建录音暂存文件失败：{err}"));
                cx.notify();
                return;
            }
        };

        self.show_output_picker = false;
        self.show_input_picker = false;
        self.error_message = None;
        self.copied_to_clipboard = false;
        self.esc_detector.reset();

        let temp_path_for_cleanup = temp_path.clone();
        let config = RecordingConfig {
            output_device_id: self.selected_output_id.clone(),
            input_device_id: self.selected_input_id.clone(),
            include_mic: self.include_mic && !self.devices.inputs.is_empty(),
            format: self.format,
            output_override: Some(temp_path),
        };

        match ActiveRecording::start(config) {
            Ok(recording) => {
                self.active = Some(recording);
                let poll_task = cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                        let should_continue = this
                            .update(cx, |view, cx| {
                                let Some(active) = view.active.as_ref() else {
                                    return false;
                                };
                                if active
                                    .metrics
                                    .stopped_unexpectedly
                                    .load(std::sync::atomic::Ordering::Relaxed)
                                {
                                    view.stop_recording(cx);
                                    return false;
                                }
                                let _ = view.esc_detector.is_armed(Instant::now());
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);
                        if !should_continue {
                            break;
                        }
                    }
                });
                self._poll_task = Some(poll_task);
                cx.notify();
            }
            Err(err) => {
                let _ = std::fs::remove_file(&temp_path_for_cleanup);
                self.error_message = Some(format!("无法开始录音：{err}"));
                cx.notify();
            }
        }
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self._poll_task = None;
        self.esc_detector.reset();
        let Some(recording) = self.active.take() else {
            return;
        };
        match recording.stop() {
            Ok(result) => {
                self.pending_save = Some(result);
                self.last_result = None;
                self.copied_to_clipboard = false;
                self.error_message = None;
            }
            Err(err) => {
                self.error_message = Some(format!("停止录音失败：{err}"));
            }
        }
        cx.notify();
    }

    fn confirm_save_pending(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_save.as_ref() else {
            return;
        };
        let target_path = match next_output_path(&get_recordings_dir(), pending.format.ext()) {
            Ok(p) => p,
            Err(err) => {
                self.error_message = Some(format!("生成保存路径失败：{err}"));
                cx.notify();
                return;
            }
        };
        if let Err(err) = move_file_safe(&pending.path, &target_path) {
            self.error_message =
                Some(format!("保存录音文件失败（暂存文件已保留，可重试）：{err}"));
            cx.notify();
            return;
        }
        let mut saved = self.pending_save.take().expect("pending_save checked");
        saved.path = target_path;
        let path_str = saved.path.to_string_lossy().into_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(path_str));
        self.copied_to_clipboard = true;
        self.last_result = Some(saved);
        self.error_message = None;
        cx.notify();
    }

    fn discard_pending(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_save.take() else {
            return;
        };
        if let Err(err) = std::fs::remove_file(&pending.path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            self.error_message = Some(format!("清理暂存录音文件失败：{err}"));
        } else {
            self.error_message = None;
        }
        cx.notify();
    }

    pub fn handle_window_close(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            // 录音进行中关闭窗口时自动落盘保存，避免误关导致数据丢失
            self.stop_recording(cx);
            if self.pending_save.is_some() {
                self.confirm_save_pending(cx);
            }
        } else if let Some(pending) = self.pending_save.take() {
            // 已停录且在待确认状态关闭窗口时清理暂存文件
            let _ = std::fs::remove_file(&pending.path);
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                if self.pending_save.is_some() {
                    self.confirm_save_pending(cx);
                } else if self.active.is_none() {
                    self.start_recording(cx);
                }
            }
            "r" => {
                if self.active.is_none() {
                    self.refresh_devices(cx);
                }
            }
            "escape" => {
                if self.active.is_some() {
                    if self.esc_detector.feed_esc(Instant::now()) {
                        self.stop_recording(cx);
                    } else {
                        cx.notify();
                    }
                }
            }
            _ => {}
        }
    }

    fn current_output_name(&self) -> String {
        self.selected_output_id
            .as_ref()
            .and_then(|id| self.devices.outputs.iter().find(|d| &d.id == id))
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "未检测到可用扬声器".to_string())
    }

    fn current_input_name(&self) -> String {
        if !self.include_mic {
            return "已关闭（仅系统声）".to_string();
        }
        if self.devices.inputs.is_empty() {
            return "未检测到麦克风".to_string();
        }
        self.selected_input_id
            .as_ref()
            .and_then(|id| self.devices.inputs.iter().find(|d| &d.id == id))
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "默认麦克风".to_string())
    }
}

// ============================================================================
// 主渲染树
// ============================================================================

impl Render for RecorderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette();
        let is_recording = self.active.is_some();
        let has_pending = self.pending_save.is_some();
        let has_saved = self.last_result.is_some();
        let now = Instant::now();
        let esc_remaining = if is_recording {
            self.esc_detector.remaining_secs(now)
        } else {
            None
        };

        let (elapsed_secs, live_bytes, sys_level, mic_level, waveform, active_warnings) =
            if let Some(active) = self.active.as_ref() {
                let frames = active
                    .metrics
                    .frames_written
                    .load(std::sync::atomic::Ordering::Relaxed);
                let elapsed = if frames > 0 {
                    frames as f64 / CAPTURE_RATE as f64
                } else {
                    active.started_at.elapsed().as_secs_f64()
                };
                (
                    elapsed,
                    active
                        .metrics
                        .bytes_written
                        .load(std::sync::atomic::Ordering::Relaxed),
                    active.metrics.sys_level(),
                    active.metrics.mic_level(),
                    active.metrics.waveform_snapshot(),
                    active.metrics.warnings_snapshot(),
                )
            } else if let Some(pending) = self.pending_save.as_ref() {
                (
                    pending.duration_secs,
                    pending.file_size_bytes,
                    0.0,
                    0.0,
                    vec![0.0; WAVEFORM_BARS],
                    Vec::new(),
                )
            } else {
                (0.0, 0, 0.0, 0.0, vec![0.0; WAVEFORM_BARS], Vec::new())
            };

        let recordings_dir = get_recordings_dir();
        let mic_available = !self.devices.inputs.is_empty();
        let mic_active = self.include_mic && mic_available;
        let last_auto_height = Rc::clone(&self.last_auto_height);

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
                            .pt_3()
                            .pb_4()
                            .gap_3()
                            // 1. 顶部精密硬件状态条（无重复大标题）
                            .child(self.render_top_rail(p, is_recording, has_pending, has_saved, cx))
                            // 2. 凹陷式 OLED 遥测视窗
                            .child(render_oled_viewport(
                                p,
                                is_recording,
                                has_pending,
                                self.format,
                                mic_active,
                                elapsed_secs,
                                live_bytes,
                                sys_level,
                                mic_level,
                                &waveform,
                            ))
                            // 3. 双按 Esc 倒计时提示条（仅录音中首次按 Esc 时出现）
                            .when_some(esc_remaining, |el, rem| {
                                el.child(render_esc_countdown_bar(p, rem))
                            })
                            // 4. 居中物理圆形录音控制台
                            .child(self.render_transport_deck(p, is_recording, has_pending, cx))
                            // 5. 停录后待确认保存面板
                            .when_some(self.pending_save.as_ref(), |el, pending| {
                                el.child(self.render_pending_save_panel(p, pending, cx))
                            })
                            // 6. 运行中警告提示
                            .when(!active_warnings.is_empty(), |el| {
                                el.child(render_warning_strip(p, &active_warnings))
                            })
                            // 7. 错误提示
                            .when_some(self.error_message.as_ref(), |el, msg| {
                                el.child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .rounded(px(5.0))
                                        .bg(rgb(p.err_bg))
                                        .border_1()
                                        .border_color(rgba(p.err_border))
                                        .text_size(px(11.5))
                                        .text_color(rgb(p.err_fg))
                                        .child(msg.clone()),
                                )
                            })
                            // 8. 紧凑底部路由矩阵（1px 细线行布局）
                            .child(self.render_routing_matrix(
                                p,
                                is_recording,
                                &recordings_dir,
                                cx,
                            ))
                            // 9. 保存成功结果面板
                            .when_some(self.last_result.as_ref(), |el, res| {
                                el.child(self.render_saved_panel(p, res, cx))
                            }),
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

        let (theme_icon, theme_label) = match self.theme {
            ThemeMode::Field => (ICON_MOON, "DARK"),
            ThemeMode::Obsidian => (ICON_SUN, "FIELD"),
        };

        div()
            .pb_2p5()
            .border_b_1()
            .border_color(rgb(p.grid_line))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            // 左侧状态指示灯 + 状态代码与中文标签
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(rgb(led_color)),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .font_features(tnum())
                            .text_size(px(11.0))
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
                            .text_size(px(11.0))
                            .text_color(rgb(p.grid_line))
                            .child("/"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(p.text_secondary))
                            .child(label),
                    ),
            )
            // 右侧主题切换 + 刷新设备图标钮
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .id("btn-theme-toggle")
                            .h(px(24.0))
                            .px_2()
                            .rounded(px(4.0))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.theme = this.theme.toggle();
                                cx.notify();
                            }))
                            .child(icon(theme_icon, 12.0, p.text_secondary))
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.0))
                                    .text_color(rgb(p.text_secondary))
                                    .child(theme_label),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-refresh-devices")
                            .h(px(24.0))
                            .px_2()
                            .rounded(px(4.0))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(!is_recording, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_devices(cx);
                                    }))
                            })
                            .child(icon(
                                ICON_REFRESH,
                                12.0,
                                if is_recording {
                                    p.text_muted
                                } else {
                                    p.text_primary
                                },
                            ))
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.0))
                                    .text_color(if is_recording {
                                        rgb(p.text_muted)
                                    } else {
                                        rgb(p.text_secondary)
                                    })
                                    .child("R"),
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
            // 左侧快捷键提示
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
                            .text_size(px(11.5))
                            .text_color(rgb(p.text_secondary))
                            .child(left_caption),
                    ),
            )
            // 居中圆环凹槽 + 信号橘红物理主按键
            .child(
                div()
                    .flex_none()
                    .w(px(68.0))
                    .h(px(68.0))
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
                            .w(px(54.0))
                            .h(px(54.0))
                            .rounded_full()
                            .bg(rgb(p.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .on_click(cx.listener(|this, _, _, cx| this.stop_recording(cx)))
                            // 居中圆角方块停止芯
                            .child(
                                div()
                                    .w(px(17.0))
                                    .h(px(17.0))
                                    .rounded(px(3.5))
                                    .bg(rgb(0xFAF9F6)),
                            )
                    } else if has_pending {
                        div()
                            .id("btn-start-locked")
                            .w(px(54.0))
                            .h(px(54.0))
                            .rounded_full()
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .w(px(14.0))
                                    .h(px(3.0))
                                    .rounded_full()
                                    .bg(rgb(p.text_muted)),
                            )
                    } else {
                        div()
                            .id("btn-start-recording")
                            .w(px(54.0))
                            .h(px(54.0))
                            .rounded_full()
                            .bg(rgb(p.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .on_click(cx.listener(|this, _, _, cx| this.start_recording(cx)))
                            // 待机实心圆芯
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded_full()
                                    .bg(rgb(0xFAF9F6)),
                            )
                    }),
            )
            // 右侧对称录制态提示
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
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
                            .text_size(px(11.5))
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
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(rgb(p.accent)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text_primary))
                                    .child("录音已完成，是否保存？"),
                            ),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .font_features(tnum())
                            .text_size(px(10.0))
                            .text_color(rgb(p.accent))
                            .child("PENDING"),
                    ),
            )
            .child(
                div()
                    .font_family(FONT_MONO)
                    .font_features(tnum())
                    .text_size(px(11.0))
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
                    .pt_0p5()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-confirm-save")
                            .flex_1()
                            .h(px(32.0))
                            .px_3()
                            .rounded(px(5.0))
                            .bg(rgb(p.action_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.action_hover)))
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_save_pending(cx)))
                            .child(icon(ICON_CHECK, 13.0, p.action_fg))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.action_fg))
                                    .child("保存录音"),
                            )
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(9.5))
                                    .text_color(rgb(p.text_muted))
                                    .child("ENTER"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-discard-recording")
                            .h(px(32.0))
                            .px_3()
                            .rounded(px(5.0))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(rgba(p.accent_tint))
                                    .border_color(rgba(p.accent_border))
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.discard_pending(cx)))
                            .child(icon(ICON_TRASH, 13.0, p.text_secondary))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(p.text_secondary))
                                    .child("不保存"),
                            ),
                    ),
            )
    }

    fn render_routing_matrix(
        &self,
        p: Palette,
        is_recording: bool,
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
            // 矩阵微标题栏
            .child(
                div()
                    .px_3()
                    .py_1p5()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text_secondary))
                            .child("I/O ROUTING"),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .text_color(if is_recording {
                                rgb(p.accent)
                            } else {
                                rgb(p.text_muted)
                            })
                            .child(if is_recording {
                                "LOCKED · 录音中"
                            } else {
                                "WASAPI"
                            }),
                    ),
            )
            // 行 1：系统输出设备
            .child(self.render_output_row(p, is_recording, cx))
            // 行 2：麦克风与硬件拨动开关
            .child(self.render_input_row(p, is_recording, cx))
            // 行 3：输出格式分段开关
            .child(self.render_format_row(p, is_recording, cx))
            // 行 4：保存目录
            .child(render_save_dir_row(p, recordings_dir))
    }

    fn render_output_row(
        &self,
        p: Palette,
        is_recording: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let can_expand = !is_recording && self.devices.outputs.len() > 1;
        let current_name = self.current_output_name();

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
                            .w(px(74.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(icon(ICON_SPEAKER, 13.0, p.text_secondary))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(p.text_secondary))
                                    .child("系统输出"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-output-picker")
                            .flex_1()
                            .min_w_0()
                            .h(px(26.0))
                            .px_2()
                            .rounded(px(4.0))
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
                                    .text_size(px(11.5))
                                    .text_color(if is_recording {
                                        rgb(p.text_secondary)
                                    } else {
                                        rgb(p.text_primary)
                                    })
                                    .child(current_name),
                            )
                            .when(can_expand, |el| {
                                el.child(icon(
                                    if self.show_output_picker {
                                        ICON_CHEVRON_UP
                                    } else {
                                        ICON_CHEVRON_DOWN
                                    },
                                    12.0,
                                    p.text_secondary,
                                ))
                            }),
                    ),
            )
            .when(self.show_output_picker && can_expand, |el| {
                el.child(self.render_device_list(p, &self.devices.outputs, true, cx))
            })
    }

    fn render_input_row(
        &self,
        p: Palette,
        is_recording: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let has_inputs = !self.devices.inputs.is_empty();
        let mic_on = self.include_mic && has_inputs;
        let can_expand = !is_recording && mic_on && self.devices.inputs.len() > 1;
        let current_name = self.current_input_name();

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
                            .w(px(74.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(icon(
                                if mic_on { ICON_MIC } else { ICON_MIC_OFF },
                                13.0,
                                if mic_on {
                                    p.text_primary
                                } else {
                                    p.text_muted
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(11.5))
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
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded(px(4.0))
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
                                            .text_size(px(11.5))
                                            .text_color(if mic_on && !is_recording {
                                                rgb(p.text_primary)
                                            } else {
                                                rgb(p.text_muted)
                                            })
                                            .child(current_name),
                                    )
                                    .when(can_expand, |el| {
                                        el.child(icon(
                                            if self.show_input_picker {
                                                ICON_CHEVRON_UP
                                            } else {
                                                ICON_CHEVRON_DOWN
                                            },
                                            12.0,
                                            p.text_secondary,
                                        ))
                                    }),
                            )
                            // 硬件拨动式麦克风开关
                            .child(
                                div()
                                    .id("btn-toggle-mic")
                                    .flex_none()
                                    .w(px(30.0))
                                    .h(px(16.0))
                                    .px(px(2.0))
                                    .rounded_full()
                                    .bg(if mic_on {
                                        rgb(p.toggle_on)
                                    } else {
                                        rgb(p.toggle_off)
                                    })
                                    .flex()
                                    .items_center()
                                    .when(mic_on, |el| el.justify_end())
                                    .when(!mic_on, |el| el.justify_start())
                                    .when(!is_recording && has_inputs, |el| {
                                        el.cursor_pointer().on_click(cx.listener(
                                            |this, _, _, cx| {
                                                this.include_mic = !this.include_mic;
                                                if !this.include_mic {
                                                    this.show_input_picker = false;
                                                }
                                                cx.notify();
                                            },
                                        ))
                                    })
                                    .child(
                                        div()
                                            .w(px(12.0))
                                            .h(px(12.0))
                                            .rounded_full()
                                            .bg(rgb(p.toggle_thumb)),
                                    ),
                            ),
                    ),
            )
            .when(self.show_input_picker && can_expand, |el| {
                el.child(self.render_device_list(p, &self.devices.inputs, false, cx))
            })
    }

    fn render_format_row(
        &self,
        p: Palette,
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
                    .w(px(74.0))
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(rgb(p.text_secondary))
                    .child("输出格式"),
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
                        self.format == OutputFormat::Mp3,
                        is_recording,
                        cx.listener(|this, _, _, cx| {
                            if this.active.is_none() {
                                this.format = OutputFormat::Mp3;
                                cx.notify();
                            }
                        }),
                    ))
                    .child(format_segment(
                        p,
                        "fmt-wav",
                        "WAV · 16K",
                        self.format == OutputFormat::Wav,
                        is_recording,
                        cx.listener(|this, _, _, cx| {
                            if this.active.is_none() {
                                this.format = OutputFormat::Wav;
                                cx.notify();
                            }
                        }),
                    )),
            )
    }

    fn render_device_list(
        &self,
        p: Palette,
        list: &[crate::audio::AudioDeviceInfo],
        is_output: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected_id = if is_output {
            self.selected_output_id.as_deref()
        } else {
            self.selected_input_id.as_deref()
        };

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
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .bg(if is_selected {
                        rgb(p.panel_bg)
                    } else {
                        rgb(p.chassis_bg)
                    })
                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_output {
                            this.selected_output_id = Some(dev_id.clone());
                            this.show_output_picker = false;
                        } else {
                            this.selected_input_id = Some(dev_id.clone());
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
                                icon(ICON_CHECK, 11.5, p.accent).into_any_element()
                            } else {
                                div().w(px(11.5)).h(px(11.5)).flex_none().into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .text_size(px(11.5))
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
                                .text_size(px(9.5))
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
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let file_name = res
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("recording")
            .to_string();
        let path_for_explore = res.path.clone();
        let path_for_copy = res.path.to_string_lossy().into_owned();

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
                            .child(icon(ICON_CHECK, 13.0, p.text_primary))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .font_family(FONT_MONO)
                                    .font_features(tnum())
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text_primary))
                                    .child(file_name),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .text_color(rgb(p.text_secondary))
                            .child(if self.copied_to_clipboard {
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
                    .text_size(px(11.0))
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
                    .pt_0p5()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-reveal-file")
                            .flex_1()
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(4.0))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .on_click(move |_, _, _| {
                                let _ = open_and_select_file(&path_for_explore);
                            })
                            .child(icon(ICON_FOLDER, 12.5, p.text_primary))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(p.text_primary))
                                    .child("打开所在目录并选中"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-copy-path")
                            .h(px(30.0))
                            .px_3()
                            .rounded(px(4.0))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    path_for_copy.clone(),
                                ));
                                this.copied_to_clipboard = true;
                                cx.notify();
                            }))
                            .child(icon(
                                if self.copied_to_clipboard {
                                    ICON_CHECK
                                } else {
                                    ICON_COPY
                                },
                                12.5,
                                p.text_primary,
                            ))
                            .child(
                                div()
                                    .text_size(px(11.5))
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
    sys_level: f32,
    mic_level: f32,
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
        // OLED 顶部微读数栏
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
                        .child(
                            div()
                                .w(px(5.0))
                                .h(px(5.0))
                                .rounded_full()
                                .bg(if is_recording {
                                    rgb(OLED_ACCENT)
                                } else if has_pending {
                                    rgb(OLED_SEG_AMBER)
                                } else {
                                    rgb(OLED_SEG_OFF)
                                }),
                        )
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .font_features(tnum())
                                .text_size(px(10.0))
                                .text_color(rgb(OLED_TEXT_MUTED))
                                .child(format_code(format)),
                        ),
                )
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .font_features(tnum())
                        .text_size(px(10.0))
                        .text_color(if is_recording {
                            rgb(OLED_TEXT_BRIGHT)
                        } else {
                            rgb(OLED_TEXT_MUTED)
                        })
                        .child(right_readout),
                ),
        )
        // 主时间码（等宽 + tnum 防抖动）
        .child(
            div()
                .py_0p5()
                .flex()
                .justify_center()
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .font_features(tnum())
                        .text_size(px(40.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_recording {
                            rgb(OLED_TEXT_BRIGHT)
                        } else {
                            rgb(OLED_TEXT_STANDBY)
                        })
                        .child(format_hms(elapsed_secs)),
                ),
        )
        // 48 柱镜像对称声波 + 1px 中轴基线
        .child(render_oled_waveform(waveform, is_recording))
        // 双路 24 段式 LED 电平表
        .child(
            div()
                .pt_2()
                .border_t_1()
                .border_color(rgb(OLED_HAIRLINE))
                .flex()
                .flex_col()
                .gap_1p5()
                .child(render_led_meter_row("SYS", sys_level, is_recording, true))
                .child(render_led_meter_row(
                    "MIC",
                    if mic_active { mic_level } else { 0.0 },
                    is_recording && mic_active,
                    mic_active,
                )),
        )
}

fn render_oled_waveform(bars: &[f32], is_recording: bool) -> impl IntoElement {
    div()
        .relative()
        .h(px(46.0))
        .w_full()
        .flex()
        .items_center()
        // 极细 1px 刻度基线
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(22.5))
                .h(px(1.0))
                .bg(rgb(OLED_HAIRLINE)),
        )
        // 48 柱居中对称声波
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
                        3.0 + clamped * 39.0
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
    level: f32,
    active: bool,
    enabled: bool,
) -> impl IntoElement {
    let clamped = level.clamp(0.0, 1.0);
    let pct = (clamped * 100.0).round() as u32;
    let lit_count = if active && clamped > 0.01 {
        ((clamped * METER_SEGMENTS as f32).ceil() as usize).clamp(1, METER_SEGMENTS)
    } else {
        0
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
                .w(px(28.0))
                .flex_none()
                .font_family(FONT_MONO)
                .text_size(px(10.0))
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
                    let is_lit = idx < lit_count;
                    let ratio = (idx + 1) as f32 / METER_SEGMENTS as f32;
                    let color = if !is_lit {
                        OLED_SEG_OFF
                    } else if ratio > 0.95 {
                        OLED_ACCENT
                    } else if ratio > 0.80 {
                        OLED_SEG_AMBER
                    } else {
                        OLED_SEG_NOMINAL
                    };
                    div()
                        .flex_1()
                        .h(px(7.0))
                        .rounded(px(1.0))
                        .bg(rgb(color))
                })),
        )
        .child(
            div()
                .w(px(30.0))
                .flex_none()
                .flex()
                .justify_end()
                .font_family(FONT_MONO)
                .font_features(tnum())
                .text_size(px(10.0))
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

fn render_esc_countdown_bar(p: Palette, remaining_secs: f32) -> impl IntoElement {
    div()
        .px_3()
        .py_1p5()
        .rounded(px(5.0))
        .bg(rgba(p.accent_tint))
        .border_1()
        .border_color(rgba(p.accent_border))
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
                        .text_size(px(11.5))
                        .text_color(rgb(p.text_primary))
                        .child("再按一次 Esc 停止录音"),
                ),
        )
        .child(
            div()
                .font_family(FONT_MONO)
                .font_features(tnum())
                .text_size(px(11.5))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(p.accent))
                .child(format!("{remaining_secs:.1}s")),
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
                .w(px(74.0))
                .flex_none()
                .text_size(px(11.5))
                .text_color(rgb(p.text_secondary))
                .child("保存目录"),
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
                        .text_size(px(10.5))
                        .text_color(rgb(p.text_muted))
                        .child(recordings_dir.to_string_lossy().into_owned()),
                )
                .child(
                    div()
                        .id("btn-open-folder")
                        .flex_none()
                        .h(px(24.0))
                        .px_2()
                        .rounded(px(4.0))
                        .bg(rgb(p.chassis_bg))
                        .border_1()
                        .border_color(rgb(p.grid_line))
                        .flex()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(p.panel_hover)))
                        .on_click(move |_, _, _| {
                            let _ = open_folder(&dir_to_open);
                        })
                        .child(icon(ICON_FOLDER, 12.0, p.text_primary))
                        .child(
                            div()
                                .text_size(px(11.0))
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
        .px_2p5()
        .py_1()
        .rounded(px(3.5))
        .bg(if selected {
            rgb(p.action_bg)
        } else {
            rgb(p.chassis_bg)
        })
        .font_family(FONT_MONO)
        .font_features(tnum())
        .text_size(px(10.5))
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
        .when(!locked, |el| el.cursor_pointer().on_click(on_click))
        .child(label)
}

fn keycap(p: Palette, label: &'static str) -> impl IntoElement {
    div()
        .px_1p5()
        .py(px(1.5))
        .rounded(px(3.5))
        .bg(rgb(p.keycap_bg))
        .border_1()
        .border_color(rgb(p.keycap_border))
        .font_family(FONT_MONO)
        .font_features(tnum())
        .text_size(px(9.5))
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
                .text_size(px(11.5))
                .text_color(rgb(p.warn_fg))
                .child(format!("提示：{w}"))
        }))
}

fn format_code(fmt: OutputFormat) -> &'static str {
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
        assert_eq!(ThemeMode::Field.palette().chassis_bg, 0xECEBE6);
        assert_eq!(ThemeMode::Obsidian.palette().chassis_bg, 0x16171A);
        assert_eq!(ThemeMode::Field.palette().accent, 0xFF4D00);
    }
}
