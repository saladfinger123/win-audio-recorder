use crate::audio::{
    ActiveRecording, AudioDeviceInfo, CAPTURE_RATE, DeviceSelection, DeviceSnapshot, OutputFormat,
    RecordingConfig, RecordingResult, enumerate_devices,
};
use crate::platform::{
    AppSettings, DISCARD_CONFIRM_WINDOW_SECS, DiscardArmGuard, DoubleEscDetector,
    ORPHAN_DISCARD_CONFIRM_WINDOW_SECS, OrphanRecordingInfo, check_dir_writable,
    discover_orphan_recordings_in, get_recordings_dir, is_startup_enabled, load_settings,
    move_file_safe, next_output_path_with_stem_and_tag, next_output_path_with_tag,
    next_temp_recording_path_with_tag, repair_wav_header_if_needed, save_settings,
    set_startup_enabled, temp_recordings_dir,
};
use crate::updater::{
    ReleaseInfo, STAGE_VERIFYING, UpdateDownloadOutcome, UpdateProgress, check_latest_release,
    download_and_stage_update,
};
use anyhow::Result;
use gpui::{ClipboardItem, Context, Task};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 点击主窗口关闭按钮（X）时的决策结果（A6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCloseDecision {
    HideToTray,
    KeepOpen,
    QuitApp,
}

/// 根据托盘可用性、关闭收起偏好与当前录音状态决定点击 X 按钮的行为。
pub fn decide_main_window_close(
    has_tray: bool,
    close_to_tray: bool,
    is_recording: bool,
    has_pending: bool,
) -> WindowCloseDecision {
    if has_pending {
        if has_tray {
            WindowCloseDecision::HideToTray
        } else {
            WindowCloseDecision::KeepOpen
        }
    } else if has_tray && (close_to_tray || is_recording) {
        WindowCloseDecision::HideToTray
    } else {
        WindowCloseDecision::QuitApp
    }
}

/// 真正退出进程（托盘退出、系统关机/注销等）时的录音数据处置决策（A7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitAction {
    StopAndAutoSave,
    KeepPendingForRecovery,
    Nothing,
}

pub fn decide_quit_action(is_recording: bool, has_pending: bool) -> QuitAction {
    if is_recording {
        QuitAction::StopAndAutoSave
    } else if has_pending {
        QuitAction::KeepPendingForRecovery
    } else {
        QuitAction::Nothing
    }
}

/// 依据持久化偏好设备 ID 与当前在线设备列表解析实际录音设备与模式（B6 + A3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDeviceSelection {
    pub active_id: Option<String>,
    pub mode: DeviceSelection,
    pub preferred_missing: bool,
}

pub fn resolve_device_selection(
    preferred_id: Option<&str>,
    devices: &[AudioDeviceInfo],
    default_id: Option<&str>,
) -> ResolvedDeviceSelection {
    if let Some(pref) = preferred_id.filter(|s| !s.is_empty()) {
        if devices.iter().any(|d| d.id == pref) {
            return ResolvedDeviceSelection {
                active_id: Some(pref.to_string()),
                mode: DeviceSelection::Explicit(pref.to_string()),
                preferred_missing: false,
            };
        }
        // 已保存设备当前离线：本次临时回退到默认设备，但不清除用户的持久化选择
        let fallback = default_id
            .map(str::to_string)
            .or_else(|| devices.first().map(|d| d.id.clone()));
        return ResolvedDeviceSelection {
            active_id: fallback,
            mode: DeviceSelection::FollowDefault,
            preferred_missing: true,
        };
    }

    let active_id = default_id
        .map(str::to_string)
        .or_else(|| devices.first().map(|d| d.id.clone()));
    ResolvedDeviceSelection {
        active_id,
        mode: DeviceSelection::FollowDefault,
        preferred_missing: false,
    }
}

/// 将暂存录音安全保存到指定目标目录；自定义目录不可用时报错并保留源文件，不静默切换目录（A8）。
pub fn save_temp_file_to_dir(
    src: &Path,
    target_dir: &Path,
    is_custom_dir: bool,
    original_stem: Option<&str>,
    filename_tag: Option<&str>,
    ext: &str,
) -> Result<PathBuf> {
    if is_custom_dir {
        check_dir_writable(target_dir)?;
    } else {
        std::fs::create_dir_all(target_dir)?;
        check_dir_writable(target_dir)?;
    }
    let dst = match original_stem.filter(|s| !s.trim().is_empty()) {
        Some(stem) => next_output_path_with_stem_and_tag(target_dir, stem, filename_tag, ext)?,
        None => next_output_path_with_tag(target_dir, filename_tag, ext)?,
    };
    move_file_safe(src, &dst)?;
    Ok(dst)
}

/// 恢复单条遗留录音（A1 + A7 + A8）：先校验目标目录可写，WAV 尝试修复头部（失败则保留原文件），再使用原始时间戳与会议标签移动。
pub fn recover_orphan_to_dir(
    orphan: &OrphanRecordingInfo,
    target_dir: &Path,
    is_custom_dir: bool,
) -> Result<(PathBuf, Option<String>)> {
    if is_custom_dir {
        check_dir_writable(target_dir)?;
    } else {
        std::fs::create_dir_all(target_dir)?;
        check_dir_writable(target_dir)?;
    }

    let mut repair_warning = None;
    if orphan.is_wav {
        if let Err(err) = repair_wav_header_if_needed(&orphan.path) {
            repair_warning = Some(format!("WAV 头部修复未完成（{err}），已保留原始文件。"));
        }
    }

    let ext = if orphan.is_wav { "wav" } else { "mp3" };
    let dst = match orphan.timestamp_stem.as_deref() {
        Some(stem) => next_output_path_with_stem_and_tag(
            target_dir,
            stem,
            orphan.filename_tag.as_deref(),
            ext,
        )?,
        None => next_output_path_with_tag(target_dir, orphan.filename_tag.as_deref(), ext)?,
    };
    move_file_safe(&orphan.path, &dst)?;
    Ok((dst, repair_warning))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveErrorOrigin {
    PendingSave,
    OrphanRecovery,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveDirError {
    pub origin: SaveErrorOrigin,
    pub failed_dir: PathBuf,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Field,
    Obsidian,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Field => Self::Obsidian,
            Self::Obsidian => Self::Field,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayRecordingPhase {
    Idle,
    Recording { elapsed_secs: u64 },
    PendingSave,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayVisualState {
    pub phase: TrayRecordingPhase,
    pub meeting_reminder_enabled: bool,
    pub startup_enabled: bool,
    pub available_update_version: Option<String>,
    pub orphan_count: usize,
}

pub type TraySyncCallback = Arc<dyn Fn(TrayVisualState) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate,
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: u64,
        verifying: bool,
    },
    ReadyToRestart {
        release: ReleaseInfo,
        staged_path: PathBuf,
    },
    Restarting {
        version: String,
    },
    Error {
        message: String,
        release: Option<ReleaseInfo>,
        fallback_file: Option<PathBuf>,
    },
}

/// 应用级持久化录音与设置状态（独立于主窗口生命周期，最小化到托盘后依然存活）。
pub struct RecorderStore {
    pub theme: ThemeMode,
    pub devices: DeviceSnapshot,
    pub recordings_dir: PathBuf,
    pub custom_save_dir: Option<PathBuf>,
    pub preferred_output_id: Option<String>,
    pub preferred_input_id: Option<String>,
    pub selected_output_id: Option<String>,
    pub selected_input_id: Option<String>,
    pub output_preferred_missing: bool,
    pub input_preferred_missing: bool,
    output_selection_mode: DeviceSelection,
    input_selection_mode: DeviceSelection,
    pub include_mic: bool,
    pub format: OutputFormat,
    pub meeting_reminder_enabled: bool,
    pub close_to_tray: bool,
    pub startup_enabled: bool,
    pub compact_pos: Option<(i32, i32)>,
    pub active: Option<ActiveRecording>,
    pub active_filename_tag: Option<String>,
    pub pending_save: Option<RecordingResult>,
    pub pending_filename_tag: Option<String>,
    pub pending_entered_at: Option<Instant>,
    pub discard_arm: DiscardArmGuard,
    pub orphan_recordings: Vec<OrphanRecordingInfo>,
    pub orphan_discard_arm: DiscardArmGuard,
    pub save_dir_error: Option<SaveDirError>,
    pub frozen_waveform: Vec<f32>,
    pub last_result: Option<RecordingResult>,
    pub last_saved_at: Option<Instant>,
    pub boot_fx_played: bool,
    pub save_seq: u64,
    pub discard_seq: u64,
    pub copied_to_clipboard: bool,
    pub compact_always_on_top: bool,
    pub error_message: Option<String>,
    pub esc_detector: DoubleEscDetector,
    pub update_state: UpdateState,
    pub update_banner_dismissed: bool,
    pub ignored_update_version: Option<String>,
    latest_release: Option<ReleaseInfo>,
    prompted_update_version: Option<String>,
    update_progress: Option<Arc<UpdateProgress>>,
    tray_sync: Option<TraySyncCallback>,
    on_unexpected_stop: Option<Arc<dyn Fn() + Send + Sync>>,
    on_update_available: Option<Arc<dyn Fn(ReleaseInfo) + Send + Sync>>,
    on_update_restart: Option<Arc<dyn Fn(PathBuf) + Send + Sync>>,
    last_tray_state: Option<TrayVisualState>,
    _poll_task: Option<Task<()>>,
    _update_task: Option<Task<()>>,
    _discard_arm_task: Option<Task<()>>,
    _orphan_arm_task: Option<Task<()>>,
}

impl RecorderStore {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        let saved = load_settings();
        let custom_save_dir = saved.save_dir.map(PathBuf::from);
        let recordings_dir = custom_save_dir
            .clone()
            .unwrap_or_else(get_recordings_dir);
        let orphan_recordings = discover_orphan_recordings_in(&temp_recordings_dir(), &[]);
        let mut store = Self {
            theme: if saved.theme_dark {
                ThemeMode::Obsidian
            } else {
                ThemeMode::Field
            },
            devices: DeviceSnapshot::default(),
            recordings_dir,
            custom_save_dir,
            preferred_output_id: saved.preferred_output_id,
            preferred_input_id: saved.preferred_input_id,
            selected_output_id: None,
            selected_input_id: None,
            output_preferred_missing: false,
            input_preferred_missing: false,
            output_selection_mode: DeviceSelection::FollowDefault,
            input_selection_mode: DeviceSelection::FollowDefault,
            include_mic: saved.include_mic,
            format: if saved.format_wav {
                OutputFormat::Wav
            } else {
                OutputFormat::Mp3
            },
            meeting_reminder_enabled: saved.meeting_reminder,
            close_to_tray: saved.close_to_tray,
            startup_enabled: is_startup_enabled(),
            compact_pos: saved.compact_pos,
            active: None,
            active_filename_tag: None,
            pending_save: None,
            pending_filename_tag: None,
            pending_entered_at: None,
            discard_arm: DiscardArmGuard::new(DISCARD_CONFIRM_WINDOW_SECS),
            orphan_recordings,
            orphan_discard_arm: DiscardArmGuard::new(ORPHAN_DISCARD_CONFIRM_WINDOW_SECS),
            save_dir_error: None,
            frozen_waveform: Vec::new(),
            last_result: None,
            last_saved_at: None,
            boot_fx_played: false,
            save_seq: 0,
            discard_seq: 0,
            copied_to_clipboard: false,
            compact_always_on_top: true,
            error_message: None,
            esc_detector: DoubleEscDetector::new(2.0),
            update_state: UpdateState::Idle,
            update_banner_dismissed: false,
            ignored_update_version: saved.ignored_update_version,
            latest_release: None,
            prompted_update_version: None,
            update_progress: None,
            tray_sync: None,
            on_unexpected_stop: None,
            on_update_available: None,
            on_update_restart: None,
            last_tray_state: None,
            _poll_task: None,
            _update_task: None,
            _discard_arm_task: None,
            _orphan_arm_task: None,
        };
        store.refresh_devices_inner(true);
        store
    }

    pub fn effective_save_dir(&self) -> PathBuf {
        self.custom_save_dir
            .clone()
            .unwrap_or_else(get_recordings_dir)
    }

    pub fn has_custom_save_dir(&self) -> bool {
        self.custom_save_dir.is_some()
    }

    pub fn set_compact_pos(&mut self, pos: (i32, i32), persist: bool) {
        let changed = self.compact_pos != Some(pos);
        self.compact_pos = Some(pos);
        if persist && changed {
            self.persist_settings();
        }
    }

    pub fn persist_compact_pos_now(&self) {
        if self.compact_pos.is_some() {
            self.persist_settings();
        }
    }

    pub fn set_tray_sync(&mut self, cb: TraySyncCallback) {
        self.tray_sync = Some(cb);
        self.last_tray_state = None;
        self.sync_tray_now();
    }

    pub fn set_unexpected_stop_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.on_unexpected_stop = Some(cb);
    }

    pub fn set_update_callbacks(
        &mut self,
        on_available: Arc<dyn Fn(ReleaseInfo) + Send + Sync>,
        on_restart: Arc<dyn Fn(PathBuf) + Send + Sync>,
    ) {
        self.on_update_available = Some(on_available);
        self.on_update_restart = Some(on_restart);
    }

    pub fn available_update_version(&self) -> Option<String> {
        match &self.update_state {
            UpdateState::Available(r)
            | UpdateState::Downloading { release: r, .. }
            | UpdateState::ReadyToRestart { release: r, .. } => Some(r.version.clone()),
            UpdateState::Restarting { version } => Some(version.clone()),
            _ => self.latest_release.as_ref().map(|r| r.version.clone()),
        }
    }

    pub fn should_show_update_popup(&self, version: &str) -> bool {
        if self.active.is_some() || self.pending_save.is_some() {
            return false;
        }
        if self.ignored_update_version.as_deref() == Some(version) {
            return false;
        }
        self.prompted_update_version.as_deref() != Some(version)
    }

    pub fn mark_update_prompted(&mut self, version: &str) {
        self.prompted_update_version = Some(version.to_string());
    }

    pub fn is_recording(&self) -> bool {
        self.active.is_some()
    }

    pub fn has_pending(&self) -> bool {
        self.pending_save.is_some()
    }

    pub fn should_suppress_meeting_reminder(&self) -> bool {
        !self.meeting_reminder_enabled || self.active.is_some() || self.pending_save.is_some()
    }

    pub fn current_elapsed_secs(&self) -> f64 {
        if let Some(active) = self.active.as_ref() {
            let frames = active.metrics.frames_written.load(Ordering::Relaxed);
            if frames > 0 {
                frames as f64 / CAPTURE_RATE as f64
            } else {
                active.started_at.elapsed().as_secs_f64()
            }
        } else if let Some(pending) = self.pending_save.as_ref() {
            pending.duration_secs
        } else {
            0.0
        }
    }

    pub fn tray_visual_state(&self) -> TrayVisualState {
        let phase = if self.active.is_some() {
            TrayRecordingPhase::Recording {
                elapsed_secs: self.current_elapsed_secs().max(0.0) as u64,
            }
        } else if self.pending_save.is_some() {
            TrayRecordingPhase::PendingSave
        } else {
            TrayRecordingPhase::Idle
        };
        TrayVisualState {
            phase,
            meeting_reminder_enabled: self.meeting_reminder_enabled,
            startup_enabled: self.startup_enabled,
            available_update_version: self.available_update_version(),
            orphan_count: self.orphan_recordings.len(),
        }
    }

    fn sync_tray_now(&mut self) {
        let state = self.tray_visual_state();
        if self.last_tray_state.as_ref() == Some(&state) {
            return;
        }
        self.last_tray_state = Some(state.clone());
        if let Some(cb) = self.tray_sync.as_ref() {
            cb(state);
        }
    }

    fn persist_settings(&self) {
        save_settings(&AppSettings {
            theme_dark: self.theme == ThemeMode::Obsidian,
            format_wav: self.format == OutputFormat::Wav,
            include_mic: self.include_mic,
            meeting_reminder: self.meeting_reminder_enabled,
            close_to_tray: self.close_to_tray,
            ignored_update_version: self.ignored_update_version.clone(),
            preferred_output_id: self.preferred_output_id.clone(),
            preferred_input_id: self.preferred_input_id.clone(),
            compact_pos: self.compact_pos,
            save_dir: self
                .custom_save_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        });
    }

    fn refresh_devices_inner(&mut self, clear_error: bool) {
        self.recordings_dir = self.effective_save_dir();
        match enumerate_devices() {
            Ok(snapshot) => {
                let out_res = resolve_device_selection(
                    self.preferred_output_id.as_deref(),
                    &snapshot.outputs,
                    snapshot.default_output_id.as_deref(),
                );
                self.selected_output_id = out_res.active_id;
                self.output_selection_mode = out_res.mode;
                self.output_preferred_missing = out_res.preferred_missing;

                let in_res = resolve_device_selection(
                    self.preferred_input_id.as_deref(),
                    &snapshot.inputs,
                    snapshot.default_input_id.as_deref(),
                );
                self.selected_input_id = in_res.active_id;
                self.input_selection_mode = in_res.mode;
                self.input_preferred_missing = in_res.preferred_missing;

                self.devices = snapshot;
                if clear_error {
                    self.error_message = None;
                }
            }
            Err(err) => {
                if clear_error || self.error_message.is_none() {
                    self.error_message = Some(format!("检测音频设备失败：{err}"));
                }
            }
        }
    }

    pub fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        self.refresh_devices_inner(true);
        cx.notify();
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.theme = self.theme.toggle();
        self.persist_settings();
        cx.notify();
    }

    pub fn toggle_include_mic(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || self.devices.inputs.is_empty() {
            return;
        }
        self.include_mic = !self.include_mic;
        self.persist_settings();
        cx.notify();
    }

    pub fn set_format(&mut self, format: OutputFormat, cx: &mut Context<Self>) {
        if self.active.is_some() || self.format == format {
            return;
        }
        self.format = format;
        self.persist_settings();
        cx.notify();
    }

    pub fn select_output(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        self.preferred_output_id = id.filter(|s| !s.is_empty());
        let resolved = resolve_device_selection(
            self.preferred_output_id.as_deref(),
            &self.devices.outputs,
            self.devices.default_output_id.as_deref(),
        );
        self.selected_output_id = resolved.active_id;
        self.output_selection_mode = resolved.mode;
        self.output_preferred_missing = resolved.preferred_missing;
        self.persist_settings();
        cx.notify();
    }

    pub fn select_input(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        self.preferred_input_id = id.filter(|s| !s.is_empty());
        let resolved = resolve_device_selection(
            self.preferred_input_id.as_deref(),
            &self.devices.inputs,
            self.devices.default_input_id.as_deref(),
        );
        self.selected_input_id = resolved.active_id;
        self.input_selection_mode = resolved.mode;
        self.input_preferred_missing = resolved.preferred_missing;
        self.persist_settings();
        cx.notify();
    }

    /// 更改自定义保存目录（选择前实测可写，不可写则保留原目录并报错；不移动历史文件）。
    pub fn set_custom_save_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if let Err(err) = check_dir_writable(&dir) {
            self.error_message = Some(format!("所选保存目录不可写入，已保留原目录：{err}"));
            cx.notify();
            return;
        }
        let default_dir = get_recordings_dir();
        if dir == default_dir {
            self.custom_save_dir = None;
        } else {
            self.custom_save_dir = Some(dir);
        }
        self.recordings_dir = self.effective_save_dir();
        self.save_dir_error = None;
        self.error_message = None;
        self.persist_settings();
        cx.notify();
    }

    /// 恢复默认保存目录 `Documents\Recordings`。
    pub fn reset_save_dir_to_default(&mut self, cx: &mut Context<Self>) {
        self.custom_save_dir = None;
        self.recordings_dir = get_recordings_dir();
        self.save_dir_error = None;
        self.error_message = None;
        self.persist_settings();
        cx.notify();
    }

    pub fn toggle_meeting_reminder(&mut self, cx: &mut Context<Self>) {
        self.meeting_reminder_enabled = !self.meeting_reminder_enabled;
        self.persist_settings();
        self.sync_tray_now();
        cx.notify();
    }

    pub fn toggle_startup(&mut self, cx: &mut Context<Self>) {
        let target = !self.startup_enabled;
        match set_startup_enabled(target) {
            Ok(()) => {
                self.startup_enabled = target;
                self.error_message = None;
            }
            Err(err) => {
                self.error_message = Some(format!("切换开机自启失败：{err}"));
            }
        }
        self.sync_tray_now();
        cx.notify();
    }

    pub fn start_recording(&mut self, cx: &mut Context<Self>) -> bool {
        self.start_recording_with_tag(None, cx)
    }

    pub fn start_recording_with_tag(
        &mut self,
        filename_tag: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active.is_some() || self.pending_save.is_some() {
            return false;
        }
        // 开录前自动刷新活跃设备列表，确保热插拔耳机或切换默认播放设备立即生效
        self.refresh_devices_inner(true);
        if self.devices.outputs.is_empty() {
            self.error_message =
                Some("未检测到可用的系统音频输出设备，无法启动 Loopback 采集。".to_string());
            cx.notify();
            return false;
        }

        let temp_path = match next_temp_recording_path_with_tag(
            filename_tag.as_deref(),
            self.format.ext(),
        ) {
            Ok(p) => p,
            Err(err) => {
                self.error_message = Some(format!("创建录音暂存文件失败：{err}"));
                cx.notify();
                return false;
            }
        };

        self.error_message = None;
        self.save_dir_error = None;
        self.copied_to_clipboard = false;
        self.frozen_waveform.clear();
        self.pending_entered_at = None;
        self.discard_arm.reset();
        self._discard_arm_task = None;
        self.esc_detector.reset();

        let temp_path_for_cleanup = temp_path.clone();
        let config = RecordingConfig {
            output_selection: self.output_selection_mode.clone(),
            input_selection: self.input_selection_mode.clone(),
            include_mic: self.include_mic && !self.devices.inputs.is_empty(),
            format: self.format,
            output_override: Some(temp_path),
        };

        match ActiveRecording::start(config) {
            Ok(recording) => {
                self.active = Some(recording);
                self.active_filename_tag = filename_tag;
                let poll_task = cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(33))
                            .await;
                        let should_continue = this
                            .update(cx, |store, cx| {
                                let Some(active) = store.active.as_ref() else {
                                    return false;
                                };
                                if active.metrics.stopped_unexpectedly.load(Ordering::Relaxed) {
                                    store.stop_recording(cx);
                                    store.refresh_devices_inner(false);
                                    if let Some(cb) = store.on_unexpected_stop.as_ref() {
                                        cb();
                                    }
                                    return false;
                                }
                                let _ = store.esc_detector.is_armed(Instant::now());
                                store.sync_tray_now();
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
                self.sync_tray_now();
                cx.notify();
                true
            }
            Err(err) => {
                let _ = std::fs::remove_file(&temp_path_for_cleanup);
                self.active_filename_tag = None;
                self.error_message = Some(format!("无法开始录音：{err}"));
                cx.notify();
                false
            }
        }
    }

    pub fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self._poll_task = None;
        self.esc_detector.reset();
        self.discard_arm.reset();
        self._discard_arm_task = None;
        self.save_dir_error = None;
        let Some(recording) = self.active.take() else {
            return;
        };
        let last_waveform = recording.metrics.waveform_snapshot();
        let filename_tag = self.active_filename_tag.take();
        let temp_path = recording.path.clone();
        let fmt = recording.format;
        match recording.stop() {
            Ok(result) => {
                self.pending_save = Some(result);
                self.pending_filename_tag = filename_tag;
                self.pending_entered_at = Some(Instant::now());
                self.frozen_waveform = last_waveform;
                self.last_result = None;
                self.copied_to_clipboard = false;
                self.error_message = None;
            }
            Err(err) => {
                self.frozen_waveform.clear();
                self.pending_entered_at = None;
                let file_len = std::fs::metadata(&temp_path).map(|m| m.len()).unwrap_or(0);
                let is_empty = file_len == 0 || (fmt == OutputFormat::Wav && file_len <= 44);
                if is_empty {
                    let _ = std::fs::remove_file(&temp_path);
                    self.error_message = Some(format!("停止录音失败：{err}"));
                } else {
                    // 若磁盘已有有效音频但封包返回错误，仍进入待保存确认并标记时长未知（删除时强制二次确认）
                    self.pending_save = Some(RecordingResult {
                        path: temp_path,
                        duration_secs: 0.0,
                        duration_unknown: true,
                        file_size_bytes: file_len,
                        format: fmt,
                        warnings: vec![format!("停录封包异常（{err}），已保留暂存音频供确认保存。")],
                        write_error: Some(err.to_string()),
                    });
                    self.pending_filename_tag = filename_tag;
                    self.pending_entered_at = Some(Instant::now());
                    self.error_message = None;
                }
            }
        }
        self.sync_tray_now();
        cx.notify();
    }

    pub fn confirm_save_pending(&mut self, cx: &mut Context<Self>) {
        self.confirm_save_pending_inner(false, cx);
    }

    /// 当自定义保存目录不可用时，由用户显式点击「保存到默认目录」触发（不静默修改已配置的保存目录）。
    pub fn confirm_save_pending_to_default(&mut self, cx: &mut Context<Self>) {
        self.confirm_save_pending_inner(true, cx);
    }

    fn confirm_save_pending_inner(&mut self, force_default_dir: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_save.as_ref() else {
            return;
        };
        let (target_dir, is_custom) = if force_default_dir {
            (get_recordings_dir(), false)
        } else {
            (self.effective_save_dir(), self.custom_save_dir.is_some())
        };

        let saved_path = match save_temp_file_to_dir(
            &pending.path,
            &target_dir,
            is_custom,
            None,
            self.pending_filename_tag.as_deref(),
            pending.format.ext(),
        ) {
            Ok(p) => p,
            Err(err) => {
                if is_custom {
                    self.save_dir_error = Some(SaveDirError {
                        origin: SaveErrorOrigin::PendingSave,
                        failed_dir: target_dir,
                        detail: err.to_string(),
                    });
                    self.error_message = None;
                } else {
                    self.error_message =
                        Some(format!("保存录音文件失败（暂存文件已保留，可重试）：{err}"));
                }
                cx.notify();
                return;
            }
        };

        let mut saved = self.pending_save.take().expect("pending_save checked");
        self.pending_filename_tag = None;
        self.pending_entered_at = None;
        self.discard_arm.reset();
        self._discard_arm_task = None;
        self.save_dir_error = None;
        self.frozen_waveform.clear();
        saved.path = saved_path;
        let path_str = saved.path.to_string_lossy().into_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(path_str));
        self.copied_to_clipboard = true;
        self.last_result = Some(saved);
        self.last_saved_at = Some(Instant::now());
        self.save_seq = self.save_seq.wrapping_add(1);
        self.error_message = None;
        self.sync_tray_now();
        cx.notify();
    }

    /// 处理待保存区「不保存」点击：未知时长或 ≥ 30 秒录音首次点击进入 3 秒二次确认态，二次点击才删除；已知 < 30 秒单次删除（A4）。
    pub fn request_discard_pending(&mut self, cx: &mut Context<Self>) {
        let Some(known_duration) = self
            .pending_save
            .as_ref()
            .map(|p| (!p.duration_unknown).then_some(p.duration_secs))
        else {
            return;
        };
        if !self.discard_arm.click_for_recording(known_duration, Instant::now()) {
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(
                        (DISCARD_CONFIRM_WINDOW_SECS * 1000.0) as u64 + 60,
                    ))
                    .await;
                let _ = this.update(cx, |store, cx| {
                    let _ = store.discard_arm.is_armed(Instant::now());
                    store._discard_arm_task = None;
                    cx.notify();
                });
            });
            self._discard_arm_task = Some(task);
            cx.notify();
            return;
        }
        self.discard_pending_confirmed(cx);
    }

    pub fn is_discard_pending_armed(&self) -> bool {
        self.discard_arm.is_armed_readonly(Instant::now())
    }

    fn discard_pending_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_save.take() else {
            return;
        };
        self.pending_filename_tag = None;
        self.pending_entered_at = None;
        self.discard_arm.reset();
        self._discard_arm_task = None;
        self.save_dir_error = None;
        self.frozen_waveform.clear();
        self.discard_seq = self.discard_seq.wrapping_add(1);
        if let Err(err) = std::fs::remove_file(&pending.path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            self.error_message = Some(format!("清理暂存录音文件失败：{err}"));
        } else {
            self.error_message = None;
        }
        self.sync_tray_now();
        cx.notify();
    }

    /// 保存全部启动时发现的未保存遗留录音（A1 + A7 + A8）。
    pub fn save_all_orphans(&mut self, cx: &mut Context<Self>) {
        self.save_all_orphans_inner(false, cx);
    }

    pub fn save_all_orphans_to_default(&mut self, cx: &mut Context<Self>) {
        self.save_all_orphans_inner(true, cx);
    }

    fn save_all_orphans_inner(&mut self, force_default_dir: bool, cx: &mut Context<Self>) {
        if self.orphan_recordings.is_empty() {
            return;
        }
        let (target_dir, is_custom) = if force_default_dir {
            (get_recordings_dir(), false)
        } else {
            (self.effective_save_dir(), self.custom_save_dir.is_some())
        };

        // 先整体校验目标目录可写性，不可用时完整保留全部遗留文件并提供重试/默认目录选项
        let dir_check = if is_custom {
            check_dir_writable(&target_dir)
        } else {
            std::fs::create_dir_all(&target_dir).map_err(anyhow::Error::from)
                .and_then(|_| check_dir_writable(&target_dir))
        };
        if let Err(err) = dir_check {
            if is_custom {
                self.save_dir_error = Some(SaveDirError {
                    origin: SaveErrorOrigin::OrphanRecovery,
                    failed_dir: target_dir,
                    detail: err.to_string(),
                });
                self.error_message = None;
            } else {
                self.error_message = Some(format!("保存未恢复录音失败：{err}"));
            }
            cx.notify();
            return;
        }

        let mut remaining = Vec::new();
        let mut last_saved: Option<RecordingResult> = None;
        let mut errors = Vec::new();

        for orphan in std::mem::take(&mut self.orphan_recordings) {
            match recover_orphan_to_dir(&orphan, &target_dir, is_custom) {
                Ok((dst, warn)) => {
                    let size = std::fs::metadata(&dst)
                        .map(|m| m.len())
                        .unwrap_or(orphan.size_bytes);
                    let mut warnings = Vec::new();
                    if let Some(w) = warn {
                        warnings.push(w);
                    }
                    last_saved = Some(RecordingResult {
                        path: dst,
                        duration_secs: 0.0,
                        duration_unknown: true,
                        file_size_bytes: size,
                        format: if orphan.is_wav {
                            OutputFormat::Wav
                        } else {
                            OutputFormat::Mp3
                        },
                        warnings,
                        write_error: None,
                    });
                }
                Err(err) => {
                    errors.push(format!(
                        "{}：{err}",
                        orphan
                            .path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("pending")
                    ));
                    remaining.push(orphan);
                }
            }
        }

        self.orphan_recordings = remaining;
        self.orphan_discard_arm.reset();
        self._orphan_arm_task = None;
        self.save_dir_error = None;

        if let Some(res) = last_saved {
            let path_str = res.path.to_string_lossy().into_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(path_str));
            self.copied_to_clipboard = true;
            self.last_result = Some(res);
            self.last_saved_at = Some(Instant::now());
            self.save_seq = self.save_seq.wrapping_add(1);
        }
        if errors.is_empty() {
            self.error_message = None;
        } else {
            self.error_message = Some(format!(
                "部分未保存录音恢复失败（已保留暂存文件）：{}",
                errors.join("；")
            ));
        }
        self.sync_tray_now();
        cx.notify();
    }

    /// 遗留录音「丢弃」按钮：固定需要二次点击确认（A1）。
    pub fn request_discard_orphans(&mut self, cx: &mut Context<Self>) {
        if self.orphan_recordings.is_empty() {
            return;
        }
        if !self
            .orphan_discard_arm
            .click_with_requirement(true, Instant::now())
        {
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(
                        (ORPHAN_DISCARD_CONFIRM_WINDOW_SECS * 1000.0) as u64 + 60,
                    ))
                    .await;
                let _ = this.update(cx, |store, cx| {
                    let _ = store.orphan_discard_arm.is_armed(Instant::now());
                    store._orphan_arm_task = None;
                    cx.notify();
                });
            });
            self._orphan_arm_task = Some(task);
            cx.notify();
            return;
        }

        let mut remaining = Vec::new();
        let mut errs = Vec::new();
        for orphan in std::mem::take(&mut self.orphan_recordings) {
            if let Err(err) = std::fs::remove_file(&orphan.path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                errs.push(err.to_string());
                remaining.push(orphan);
            }
        }
        self.orphan_recordings = remaining;
        self.orphan_discard_arm.reset();
        self._orphan_arm_task = None;
        if self.save_dir_error.as_ref().is_some_and(|e| e.origin == SaveErrorOrigin::OrphanRecovery) {
            self.save_dir_error = None;
        }
        if errs.is_empty() {
            self.error_message = None;
        } else {
            self.error_message = Some(format!("丢弃部分遗留录音失败：{}", errs.join("；")));
        }
        self.sync_tray_now();
        cx.notify();
    }

    pub fn is_discard_orphans_armed(&self) -> bool {
        self.orphan_discard_arm.is_armed_readonly(Instant::now())
    }

    /// 停录刚进入待保存态的防连点保护窗口（避免快速双点停止键误触发原位保存或丢弃）。
    pub fn is_pending_action_guarded(&self) -> bool {
        self.pending_entered_at
            .is_some_and(|at| at.elapsed() < Duration::from_millis(260))
    }

    pub fn set_compact_always_on_top(&mut self, topmost: bool, cx: &mut Context<Self>) {
        if self.compact_always_on_top != topmost {
            self.compact_always_on_top = topmost;
            cx.notify();
        }
    }

    pub fn copy_saved_path(&mut self, cx: &mut Context<Self>) {
        if let Some(res) = self.last_result.as_ref() {
            let path_str = res.path.to_string_lossy().into_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(path_str));
            self.copied_to_clipboard = true;
            cx.notify();
        }
    }

    /// 进程真正退出（托盘菜单「退出程序」、系统关机/注销等）时的数据安全兜底（A7）：
    /// - 录音进行中：自动停止并尝试保存到当前保存目录；若保存失败则保留暂存文件供下次启动恢复。
    /// - 待保存确认态：绝不删除也不静默自动保存，原样保留暂存文件供下次启动通过 A1 恢复。
    pub fn finalize_for_app_quit(&mut self, cx: &mut Context<Self>) {
        if let Some(progress) = self.update_progress.take() {
            progress.cancel();
        }
        self._update_task = None;
        self.persist_compact_pos_now();
        match decide_quit_action(self.active.is_some(), self.pending_save.is_some()) {
            QuitAction::StopAndAutoSave => {
                self.stop_recording(cx);
                if self.pending_save.is_some() {
                    self.confirm_save_pending(cx);
                    // 若保存失败（例如自定义目录不可用），self.pending_save 的暂存文件依然保留在临时目录供下次恢复
                }
            }
            QuitAction::KeepPendingForRecovery => {
                // 明确保留磁盘上的 pending_* 暂存文件，不自动删除也不自动保存
            }
            QuitAction::Nothing => {}
        }
    }

    // ========================================================================
    // 自动更新检查、下载校验与一键替换状态机
    // ========================================================================

    pub fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        match &self.update_state {
            UpdateState::Checking { .. }
            | UpdateState::Downloading { .. }
            | UpdateState::ReadyToRestart { .. }
            | UpdateState::Restarting { .. } => return,
            _ => {}
        }

        if manual {
            self.update_banner_dismissed = false;
        }
        self.update_state = UpdateState::Checking { manual };
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("war-update-check".into())
            .spawn(move || {
                let res = check_latest_release(APP_VERSION);
                let _ = tx.send(res);
            });

        let task = cx.spawn(async move |this, cx| {
            let outcome = loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                match rx.try_recv() {
                    Ok(res) => break Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => continue,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
                }
            };

            let mut clear_up_to_date = false;
            let _ = this.update(cx, |store, cx| {
                match outcome {
                    Some(Ok(Some(release))) => {
                        let ignored = store.ignored_update_version.as_deref()
                            == Some(release.version.as_str());
                        if !manual && ignored {
                            store.update_state = UpdateState::Idle;
                        } else {
                            store.latest_release = Some(release.clone());
                            store.update_banner_dismissed = false;
                            store.update_state = UpdateState::Available(release.clone());
                            if !manual
                                && store.should_show_update_popup(&release.version)
                                && let Some(cb) = store.on_update_available.as_ref()
                            {
                                cb(release);
                            }
                        }
                    }
                    Some(Ok(None)) => {
                        store.latest_release = None;
                        if manual {
                            store.update_state = UpdateState::UpToDate;
                            clear_up_to_date = true;
                        } else {
                            store.update_state = UpdateState::Idle;
                        }
                    }
                    Some(Err(err)) => {
                        if manual {
                            store.update_banner_dismissed = false;
                            store.update_state = UpdateState::Error {
                                message: format!("检查更新失败：{err}"),
                                release: store.latest_release.clone(),
                                fallback_file: None,
                            };
                        } else {
                            store.update_state = UpdateState::Idle;
                        }
                    }
                    None => {
                        store.update_state = UpdateState::Idle;
                    }
                }
                store.sync_tray_now();
                cx.notify();
            });

            if clear_up_to_date {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let _ = this.update(cx, |store, cx| {
                    if store.update_state == UpdateState::UpToDate {
                        store.update_state = UpdateState::Idle;
                        cx.notify();
                    }
                });
            }
        });
        self._update_task = Some(task);
    }

    pub fn start_update(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || self.pending_save.is_some() {
            self.update_banner_dismissed = false;
            cx.notify();
            return;
        }
        let release = match &self.update_state {
            UpdateState::Available(r) => r.clone(),
            UpdateState::Error {
                release: Some(r), ..
            } => r.clone(),
            UpdateState::ReadyToRestart { .. } => {
                self.confirm_restart_update(cx);
                return;
            }
            UpdateState::Downloading { .. } | UpdateState::Restarting { .. } => return,
            _ => match self.latest_release.clone() {
                Some(r) => r,
                None => return,
            },
        };

        self.update_banner_dismissed = false;
        let progress = UpdateProgress::new(release.asset_size);
        self.update_progress = Some(Arc::clone(&progress));
        self.update_state = UpdateState::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: release.asset_size.unwrap_or(0),
            verifying: false,
        };
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel();
        let release_for_bg = release.clone();
        let progress_for_bg = Arc::clone(&progress);
        let _ = std::thread::Builder::new()
            .name("war-update-dl".into())
            .spawn(move || {
                let res = download_and_stage_update(&release_for_bg, &progress_for_bg);
                let _ = tx.send(res);
            });

        let task = cx.spawn(async move |this, cx| {
            let outcome = loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                match rx.try_recv() {
                    Ok(res) => break Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        let dl = progress.downloaded_bytes.load(Ordering::Relaxed);
                        let tot = progress.total_bytes.load(Ordering::Relaxed);
                        let verifying = progress.stage.load(Ordering::Relaxed) == STAGE_VERIFYING;
                        let keep = this
                            .update(cx, |store, cx| {
                                if let UpdateState::Downloading {
                                    downloaded,
                                    total,
                                    verifying: v,
                                    ..
                                } = &mut store.update_state
                                {
                                    *downloaded = dl;
                                    *total = tot;
                                    *v = verifying;
                                    cx.notify();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !keep {
                            break None;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
                }
            };

            let _ = this.update(cx, |store, cx| {
                store.update_progress = None;
                let Some(outcome) = outcome else {
                    return;
                };
                match outcome {
                    Ok(UpdateDownloadOutcome::Staged { staged_path }) => {
                        if store.active.is_some() || store.pending_save.is_some() {
                            store.update_state = UpdateState::ReadyToRestart {
                                release: release.clone(),
                                staged_path,
                            };
                        } else {
                            store.update_state = UpdateState::Restarting {
                                version: release.version.clone(),
                            };
                            if let Some(cb) = store.on_update_restart.as_ref() {
                                cb(staged_path);
                            }
                        }
                    }
                    Ok(UpdateDownloadOutcome::FallbackSaved { temp_file, reason }) => {
                        store.update_state = UpdateState::Error {
                            message: reason,
                            release: Some(release.clone()),
                            fallback_file: Some(temp_file),
                        };
                    }
                    Err(err) => {
                        if progress.is_cancelled() {
                            store.update_state = UpdateState::Available(release.clone());
                        } else {
                            store.update_state = UpdateState::Error {
                                message: format!("更新失败：{err}"),
                                release: Some(release.clone()),
                                fallback_file: None,
                            };
                        }
                    }
                }
                store.sync_tray_now();
                cx.notify();
            });
        });
        self._update_task = Some(task);
    }

    pub fn confirm_restart_update(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || self.pending_save.is_some() {
            return;
        }
        let UpdateState::ReadyToRestart {
            release,
            staged_path,
        } = self.update_state.clone()
        else {
            return;
        };
        self.update_state = UpdateState::Restarting {
            version: release.version,
        };
        cx.notify();
        if let Some(cb) = self.on_update_restart.as_ref() {
            cb(staged_path);
        }
    }

    pub fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        if let Some(progress) = self.update_progress.take() {
            progress.cancel();
        }
        self._update_task = None;
        if let UpdateState::Downloading { release, .. } = self.update_state.clone() {
            self.update_state = UpdateState::Available(release);
            self.sync_tray_now();
            cx.notify();
        }
    }

    pub fn dismiss_update_banner(&mut self, cx: &mut Context<Self>) {
        self.update_banner_dismissed = true;
        if matches!(self.update_state, UpdateState::Error { .. }) {
            self.update_state = self
                .latest_release
                .clone()
                .map(UpdateState::Available)
                .unwrap_or(UpdateState::Idle);
        }
        cx.notify();
    }

    pub fn reveal_update_banner(&mut self, cx: &mut Context<Self>) {
        self.update_banner_dismissed = false;
        if matches!(self.update_state, UpdateState::Idle)
            && let Some(r) = self.latest_release.clone()
        {
            self.update_state = UpdateState::Available(r);
        }
        cx.notify();
    }

    pub fn ignore_update_version(&mut self, version: String, cx: &mut Context<Self>) {
        let clean = version.trim().trim_start_matches(['v', 'V']).to_string();
        if clean.is_empty() {
            return;
        }
        self.ignored_update_version = Some(clean.clone());
        self.prompted_update_version = Some(clean);
        self.latest_release = None;
        self.update_banner_dismissed = true;
        self.update_state = UpdateState::Idle;
        self.persist_settings();
        self.sync_tray_now();
        cx.notify();
    }

    pub fn report_restart_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.update_banner_dismissed = false;
        self.update_state = UpdateState::Error {
            message,
            release: self.latest_release.clone(),
            fallback_file: None,
        };
        self.sync_tray_now();
        cx.notify();
    }

    pub fn inject_mock_update(&mut self, cx: &mut Context<Self>) {
        let mock = ReleaseInfo::mock_for_test();
        self.latest_release = Some(mock.clone());
        self.update_banner_dismissed = false;
        self.update_state = UpdateState::Available(mock.clone());
        self.sync_tray_now();
        cx.notify();
        if let Some(cb) = self.on_update_available.as_ref() {
            cb(mock);
        }
    }

    pub fn current_output_name(&self) -> String {
        let base = self
            .selected_output_id
            .as_ref()
            .and_then(|id| self.devices.outputs.iter().find(|d| &d.id == id))
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "未检测到可用扬声器".to_string());
        if self.preferred_output_id.is_none() && !self.devices.outputs.is_empty() {
            format!("跟随默认 · {base}")
        } else if self.output_preferred_missing && !self.devices.outputs.is_empty() {
            format!("暂用默认 · {base}")
        } else {
            base
        }
    }

    pub fn current_input_name(&self) -> String {
        if !self.include_mic {
            return "已关闭（仅系统声）".to_string();
        }
        if self.devices.inputs.is_empty() {
            return "未检测到麦克风".to_string();
        }
        let base = self
            .selected_input_id
            .as_ref()
            .and_then(|id| self.devices.inputs.iter().find(|d| &d.id == id))
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "默认麦克风".to_string());
        if self.preferred_input_id.is_none() {
            format!("跟随默认 · {base}")
        } else if self.input_preferred_missing {
            format!("暂用默认 · {base}")
        } else {
            base
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_window_close_decisions() {
        // 待保存态：有托盘时收起托盘（即便 close_to_tray=false），无托盘时保持打开
        assert_eq!(
            decide_main_window_close(true, false, false, true),
            WindowCloseDecision::HideToTray
        );
        assert_eq!(
            decide_main_window_close(true, true, false, true),
            WindowCloseDecision::HideToTray
        );
        assert_eq!(
            decide_main_window_close(false, false, false, true),
            WindowCloseDecision::KeepOpen
        );
        assert_eq!(
            decide_main_window_close(false, true, false, true),
            WindowCloseDecision::KeepOpen
        );

        // 录音中：有托盘时收起，无托盘时允许退出（由 on_app_quit 自动停止并保存）
        assert_eq!(
            decide_main_window_close(true, false, true, false),
            WindowCloseDecision::HideToTray
        );
        assert_eq!(
            decide_main_window_close(false, true, true, false),
            WindowCloseDecision::QuitApp
        );

        // 待机态：按 has_tray 与 close_to_tray 决定
        assert_eq!(
            decide_main_window_close(true, true, false, false),
            WindowCloseDecision::HideToTray
        );
        assert_eq!(
            decide_main_window_close(true, false, false, false),
            WindowCloseDecision::QuitApp
        );
        assert_eq!(
            decide_main_window_close(false, true, false, false),
            WindowCloseDecision::QuitApp
        );
    }

    #[test]
    fn test_quit_decisions() {
        assert_eq!(decide_quit_action(true, false), QuitAction::StopAndAutoSave);
        assert_eq!(
            decide_quit_action(false, true),
            QuitAction::KeepPendingForRecovery
        );
        assert_eq!(decide_quit_action(false, false), QuitAction::Nothing);
    }

    #[test]
    fn test_resolve_device_selection_keeps_missing_preference() {
        let devs = vec![
            AudioDeviceInfo {
                id: "dev-def".into(),
                name: "Speakers".into(),
                is_default: true,
            },
            AudioDeviceInfo {
                id: "dev-usb".into(),
                name: "USB Headset".into(),
                is_default: false,
            },
        ];

        // 跟随系统默认
        let follow = resolve_device_selection(None, &devs, Some("dev-def"));
        assert_eq!(follow.active_id.as_deref(), Some("dev-def"));
        assert_eq!(follow.mode, DeviceSelection::FollowDefault);
        assert!(!follow.preferred_missing);

        // 显式选择在线设备
        let explicit = resolve_device_selection(Some("dev-usb"), &devs, Some("dev-def"));
        assert_eq!(explicit.active_id.as_deref(), Some("dev-usb"));
        assert_eq!(explicit.mode, DeviceSelection::Explicit("dev-usb".into()));
        assert!(!explicit.preferred_missing);

        // 显式选择的设备离线：临时回退默认并标记 preferred_missing
        let missing = resolve_device_selection(Some("dev-gone"), &devs, Some("dev-def"));
        assert_eq!(missing.active_id.as_deref(), Some("dev-def"));
        assert_eq!(missing.mode, DeviceSelection::FollowDefault);
        assert!(missing.preferred_missing);
    }

    #[test]
    fn test_save_and_recover_unavailable_custom_dir_keeps_pending_file() {
        let tmp = std::env::temp_dir().join(format!("war_state_save_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let src = tmp.join("pending_42_20261226_0915__腾讯会议.mp3");
        std::fs::write(&src, b"fake-mp3-audio-payload").unwrap();

        let missing_custom = tmp.join("nonexistent_drive_folder");
        assert!(
            save_temp_file_to_dir(&src, &missing_custom, true, None, Some("腾讯会议"), "mp3")
                .is_err()
        );
        // 目标不可用时暂存文件必须完整保留
        assert!(src.exists());
        assert!(!missing_custom.exists());

        // 通过 A1 恢复到有效目录，保留原始时间戳与会议标签
        let orphan = OrphanRecordingInfo {
            path: src.clone(),
            size_bytes: 22,
            is_wav: false,
            timestamp_stem: Some("20261226_0915".to_string()),
            filename_tag: Some("腾讯会议".to_string()),
        };
        assert!(recover_orphan_to_dir(&orphan, &missing_custom, true).is_err());
        assert!(src.exists());

        let valid_dir = tmp.join("会议 归档=1");
        std::fs::create_dir_all(&valid_dir).unwrap();
        let (saved, warn) = recover_orphan_to_dir(&orphan, &valid_dir, true).unwrap();
        assert!(warn.is_none());
        assert!(!src.exists());
        assert_eq!(
            saved.file_name().unwrap().to_str().unwrap(),
            "20261226_0915_腾讯会议.mp3"
        );
        assert_eq!(std::fs::read(&saved).unwrap(), b"fake-mp3-audio-payload");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
