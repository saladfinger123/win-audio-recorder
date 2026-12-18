use crate::audio::{
    ActiveRecording, CAPTURE_RATE, DeviceSnapshot, OutputFormat, RecordingConfig, RecordingResult,
    enumerate_devices,
};
use crate::platform::{
    AppSettings, DoubleEscDetector, get_recordings_dir, is_startup_enabled, load_settings,
    move_file_safe, next_output_path_with_tag, next_temp_recording_path, save_settings,
    set_startup_enabled,
};
use crate::updater::{
    ReleaseInfo, STAGE_VERIFYING, UpdateDownloadOutcome, UpdateProgress, check_latest_release,
    download_and_stage_update,
};
use gpui::{ClipboardItem, Context, Task};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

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
    pub selected_output_id: Option<String>,
    pub selected_input_id: Option<String>,
    follow_default_output: bool,
    follow_default_input: bool,
    pub include_mic: bool,
    pub format: OutputFormat,
    pub meeting_reminder_enabled: bool,
    pub close_to_tray: bool,
    pub startup_enabled: bool,
    pub active: Option<ActiveRecording>,
    pub active_filename_tag: Option<String>,
    pub pending_save: Option<RecordingResult>,
    pub pending_filename_tag: Option<String>,
    pub pending_entered_at: Option<Instant>,
    pub frozen_waveform: Vec<f32>,
    pub last_result: Option<RecordingResult>,
    pub last_saved_at: Option<Instant>,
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
}

impl RecorderStore {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        let saved = load_settings();
        let mut store = Self {
            theme: if saved.theme_dark {
                ThemeMode::Obsidian
            } else {
                ThemeMode::Field
            },
            devices: DeviceSnapshot::default(),
            recordings_dir: get_recordings_dir(),
            selected_output_id: None,
            selected_input_id: None,
            follow_default_output: true,
            follow_default_input: true,
            include_mic: saved.include_mic,
            format: if saved.format_wav {
                OutputFormat::Wav
            } else {
                OutputFormat::Mp3
            },
            meeting_reminder_enabled: saved.meeting_reminder,
            close_to_tray: saved.close_to_tray,
            startup_enabled: is_startup_enabled(),
            active: None,
            active_filename_tag: None,
            pending_save: None,
            pending_filename_tag: None,
            pending_entered_at: None,
            frozen_waveform: Vec::new(),
            last_result: None,
            last_saved_at: None,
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
        };
        store.refresh_devices_inner(true);
        store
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
        });
    }

    fn refresh_devices_inner(&mut self, clear_error: bool) {
        self.recordings_dir = get_recordings_dir();
        match enumerate_devices() {
            Ok(snapshot) => {
                let output_valid = self
                    .selected_output_id
                    .as_ref()
                    .is_some_and(|id| snapshot.outputs.iter().any(|d| &d.id == id));
                if self.follow_default_output || !output_valid {
                    self.selected_output_id = snapshot
                        .default_output_id
                        .clone()
                        .or_else(|| snapshot.outputs.first().map(|d| d.id.clone()));
                    self.follow_default_output = true;
                }

                let input_valid = self
                    .selected_input_id
                    .as_ref()
                    .is_some_and(|id| snapshot.inputs.iter().any(|d| &d.id == id));
                if self.follow_default_input || !input_valid {
                    self.selected_input_id = snapshot
                        .default_input_id
                        .clone()
                        .or_else(|| snapshot.inputs.first().map(|d| d.id.clone()));
                    self.follow_default_input = true;
                }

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

    pub fn select_output(&mut self, id: String, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        self.follow_default_output = self.devices.default_output_id.as_deref() == Some(id.as_str());
        self.selected_output_id = Some(id);
        cx.notify();
    }

    pub fn select_input(&mut self, id: String, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        self.follow_default_input = self.devices.default_input_id.as_deref() == Some(id.as_str());
        self.selected_input_id = Some(id);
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

        let temp_path = match next_temp_recording_path(self.format.ext()) {
            Ok(p) => p,
            Err(err) => {
                self.error_message = Some(format!("创建录音暂存文件失败：{err}"));
                cx.notify();
                return false;
            }
        };

        self.error_message = None;
        self.copied_to_clipboard = false;
        self.frozen_waveform.clear();
        self.pending_entered_at = None;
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
                    self.error_message = Some(format!(
                        "停止录音异常：{err}（已录片段暂存于 {}）",
                        temp_path.display()
                    ));
                }
            }
        }
        self.sync_tray_now();
        cx.notify();
    }

    pub fn confirm_save_pending(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_save.as_ref() else {
            return;
        };
        let target_path = match next_output_path_with_tag(
            &get_recordings_dir(),
            self.pending_filename_tag.as_deref(),
            pending.format.ext(),
        ) {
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
        self.pending_filename_tag = None;
        self.pending_entered_at = None;
        self.frozen_waveform.clear();
        saved.path = target_path;
        let path_str = saved.path.to_string_lossy().into_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(path_str));
        self.copied_to_clipboard = true;
        self.last_result = Some(saved);
        self.last_saved_at = Some(Instant::now());
        self.error_message = None;
        self.sync_tray_now();
        cx.notify();
    }

    pub fn discard_pending(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_save.take() else {
            return;
        };
        self.pending_filename_tag = None;
        self.pending_entered_at = None;
        self.frozen_waveform.clear();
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

    /// 进程真正退出（托盘菜单「退出程序」）时的数据安全兜底：
    /// 录音进行中自动停止并落盘保存到 Documents\Recordings；待保存确认态直接退出则清理暂存文件。
    pub fn finalize_for_app_quit(&mut self, cx: &mut Context<Self>) {
        if let Some(progress) = self.update_progress.take() {
            progress.cancel();
        }
        self._update_task = None;
        if self.active.is_some() {
            self.stop_recording(cx);
            if self.pending_save.is_some() {
                self.confirm_save_pending(cx);
            }
        } else if let Some(pending) = self.pending_save.take() {
            self.pending_filename_tag = None;
            let _ = std::fs::remove_file(&pending.path);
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
        self.selected_output_id
            .as_ref()
            .and_then(|id| self.devices.outputs.iter().find(|d| &d.id == id))
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "未检测到可用扬声器".to_string())
    }

    pub fn current_input_name(&self) -> String {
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
