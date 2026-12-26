pub(crate) mod compact;
pub(crate) mod components;
pub(crate) mod display;
pub(crate) mod fx;
pub(crate) mod icons;
pub(crate) mod motion;
pub(crate) mod tokens;

use crate::audio::{AudioDeviceInfo, OutputFormat, RecordingResult};
use crate::platform::{
    OrphanRecordingInfo, format_hms, format_hms_parts, format_size, open_and_select_file,
    open_folder, open_url,
};
use crate::state::{
    RecorderStore, SaveDirError, SaveErrorOrigin, ThemeMode, UpdateState,
};
use crate::updater::RELEASES_PAGE_URL;
use compact::CompactRecorderView;
use components::{
    format_code, format_short, format_segmented_control, hardware_toggle, keycap,
    render_error_strip, render_warning_strip, tooltip_view,
};
use display::{MicChannelState, render_oled_viewport};
use fx::{
    DeckHaloRenderState, DigitRoller, FxEventKind, FxEventTimeline, OledWaveformRenderState,
    SparkSystem, WaveformFxState, paint_animated_checkmark, paint_deck_halo, paint_theme_sweep,
    should_request_fx_frame, stagger_row_motion,
};
use icons::{
    ICON_ALERT, ICON_BELL, ICON_BELL_OFF, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CLOSE, ICON_COMPACT,
    ICON_COPY, ICON_DOWNLOAD, ICON_EXTERNAL, ICON_FOLDER, ICON_MIC, ICON_MIC_OFF, ICON_MOON,
    ICON_REFRESH, ICON_SLIDERS, ICON_SPEAKER, ICON_SUN, ICON_TRASH, ICON_TRAY, icon,
};
use motion::{
    DURATION_BOOT_MS, DURATION_CHEVRON_MS, DURATION_DISCARD_FADE_MS, DURATION_FREEZE_MS,
    DURATION_HALO_RETRACT_MS, DURATION_IGNITION_RING_DELAY_MS, DURATION_IGNITION_RING_MS,
    DURATION_IGNITION_WAVE_MS, DURATION_PANEL_MS, DURATION_SAVE_CONVERGE_MS,
    DURATION_SAVED_FEEDBACK_MS, DURATION_THEME_MS, FX_FRAME_INTERVAL_MS, MeterBallistics,
    ease_in_out_cubic, ease_out_back, ease_out_cubic, enter_animation, recording_pulse_animation,
    spring_morph, spring_tactile,
};
use tokens::{
    OLED_SEG_AMBER, Palette, RADIUS_MD, RADIUS_SM, TEXT_ACTION, TEXT_BODY, TEXT_CAPTION,
    TEXT_ENGRAVING, TEXT_HEADING, TEXT_LABEL, focus_ring_shadows, font_mono, font_ui,
    tactile_record_shadows, tactile_well_shadows,
};

pub use compact::{COMPACT_SCREEN_MARGIN, COMPACT_WINDOW_HEIGHT, COMPACT_WINDOW_WIDTH};
pub use icons::EmbeddedAssets;

use gpui::{
    AnimationExt as _, Bounds, Context, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    PathPromptOptions, Pixels, Render, Role, SharedString, SpringAnimation, Subscription, Task,
    Transformation, Window, canvas, div, percentage, prelude::*, px, rgb, rgba, size, svg,
};
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub const DEFAULT_WINDOW_WIDTH: f32 = 464.0;
pub const INITIAL_WINDOW_HEIGHT: f32 = 472.0;
pub const MIN_WINDOW_WIDTH: f32 = 420.0;
pub const MIN_WINDOW_HEIGHT: f32 = 380.0;

const SCREEN_CHROME_MARGIN: f32 = 72.0;
const AUTO_RESIZE_EPSILON: f32 = 1.0;
const VIEWPORT_SYNC_EPSILON: f32 = 2.0;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// B4：录音中或待保存确认态隐藏「发现新版本」横幅，避免中断与高度跳动（底部链接仍保留入口）。
pub(crate) fn should_show_update_banner(
    state: &UpdateState,
    dismissed: bool,
    is_recording: bool,
    has_pending: bool,
) -> bool {
    if dismissed {
        return false;
    }
    match state {
        UpdateState::Available(_) => !is_recording && !has_pending,
        UpdateState::Downloading { .. }
        | UpdateState::ReadyToRestart { .. }
        | UpdateState::Restarting { .. }
        | UpdateState::Error { .. } => true,
        UpdateState::Idle | UpdateState::Checking { .. } | UpdateState::UpToDate => false,
    }
}

/// B5：仅当焦点位于窗口根容器本身（而非子控件）时，全局 Enter 才触发开始/保存录音。
pub(crate) fn should_handle_global_enter(root_is_focused: bool) -> bool {
    root_is_focused
}

/// 主窗口录音阶段，用于检测状态切换并自动归还键盘焦点至根容器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecorderUiPhase {
    Idle,
    Recording,
    PendingSave,
}

pub(crate) fn recorder_ui_phase(is_recording: bool, has_pending: bool) -> RecorderUiPhase {
    if is_recording {
        RecorderUiPhase::Recording
    } else if has_pending {
        RecorderUiPhase::PendingSave
    } else {
        RecorderUiPhase::Idle
    }
}

/// 录音阶段切换（含 Esc Esc、托盘、会议卡片、迷你条、异常中断）或焦点脱离当前树时，均需将焦点归还根容器。
pub(crate) fn should_refocus_root(
    prev_phase: RecorderUiPhase,
    next_phase: RecorderUiPhase,
    focused_in_root_subtree: bool,
) -> bool {
    prev_phase != next_phase || !focused_in_root_subtree
}

/// 主窗口视图（绑定 App 级 RecorderStore，销毁主窗口或切换迷你模式均不丢失录音状态）。
pub struct RecorderView {
    pub focus_handle: FocusHandle,
    store: Entity<RecorderStore>,
    on_enter_compact: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
    routing_expanded: bool,
    show_output_picker: bool,
    show_input_picker: bool,
    record_pressed: bool,
    last_phase: RecorderUiPhase,
    last_fx_phase: RecorderUiPhase,
    last_save_seq: u64,
    last_discard_seq: u64,
    last_control_mask: u32,
    last_theme: ThemeMode,
    theme_transition: Option<(ThemeMode, Instant)>,
    sys_meter: MeterBallistics,
    mic_meter: MeterBallistics,
    waveform_fx: WaveformFxState,
    fx_timeline: FxEventTimeline,
    digit_roller: DigitRoller,
    sparks: SparkSystem,
    oled_wave_origin: Rc<Cell<(f32, f32)>>,
    window_visible: Rc<Cell<bool>>,
    last_visual_tick: Option<Instant>,
    last_render_at: Option<Instant>,
    last_auto_height: Rc<Cell<Option<f32>>>,
    _fx_task: Option<Task<()>>,
    _store_sub: Subscription,
}

impl RecorderView {
    pub fn new(
        store: Entity<RecorderStore>,
        on_enter_compact: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (
            initial_theme,
            initial_frozen,
            initial_phase,
            initial_save_seq,
            initial_discard_seq,
            initial_elapsed,
            should_play_boot,
        ) = {
            let s = store.read(cx);
            let phase = recorder_ui_phase(s.is_recording(), s.has_pending());
            (
                s.theme,
                s.frozen_waveform.clone(),
                phase,
                s.save_seq,
                s.discard_seq,
                s.current_elapsed_secs(),
                !s.boot_fx_played,
            )
        };
        if should_play_boot {
            store.update(cx, |s, _| s.boot_fx_played = true);
        }

        let mut waveform_fx = WaveformFxState::default();
        if !initial_frozen.is_empty() {
            waveform_fx.freeze(&initial_frozen);
        }

        let mut digit_roller = DigitRoller::default();
        let (hh0, mm0, ss0) = format_hms_parts(initial_elapsed);
        digit_roller.update(&hh0, &mm0, &ss0, Instant::now(), true);

        let mut fx_timeline = FxEventTimeline::default();
        // M1 开机：进程内主窗口首次显示且处于待机态时仅播放一次（录音中途打开直接进入 M3/M4）
        if should_play_boot && initial_phase == RecorderUiPhase::Idle {
            fx_timeline.trigger(FxEventKind::Boot, Instant::now(), cx.reduce_motion());
        }

        let window_visible = Rc::new(Cell::new(window.visibility().is_visible()));
        let vis_for_obs = Rc::clone(&window_visible);
        let entity_weak = cx.entity().downgrade();
        window
            .observe_window_visibility(move |visibility, _window, cx| {
                let is_vis = visibility.is_visible();
                let was_vis = vis_for_obs.replace(is_vis);
                if is_vis && !was_vis {
                    let _ = entity_weak.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();

        let store_sub = cx.observe(&store, |this, store, cx| {
            let now = Instant::now();
            let reduce_motion = cx.reduce_motion();
            let (is_rec, has_pending, cur_theme, frozen_wf, cur_save_seq, cur_discard_seq) = {
                let s = store.read(cx);
                (
                    s.is_recording(),
                    s.has_pending(),
                    s.theme,
                    s.frozen_waveform.clone(),
                    s.save_seq,
                    s.discard_seq,
                )
            };

            if is_rec {
                this.show_output_picker = false;
                this.show_input_picker = false;
            }

            let next_phase = recorder_ui_phase(is_rec, has_pending);
            let prev_phase = this.last_fx_phase;
            this.last_fx_phase = next_phase;

            // 状态驱动动效触发（统一覆盖主界面、快捷键、托盘、迷你条、会议卡片与异常停止）
            if next_phase == RecorderUiPhase::Recording && prev_phase != RecorderUiPhase::Recording {
                this.waveform_fx.reset_for_new_recording();
                this.sparks.clear();
                this.fx_timeline.trigger(FxEventKind::Ignition, now, reduce_motion);
            } else if prev_phase == RecorderUiPhase::Recording
                && next_phase == RecorderUiPhase::PendingSave
            {
                if !frozen_wf.is_empty() {
                    this.waveform_fx.freeze(&frozen_wf);
                }
                this.fx_timeline.trigger(FxEventKind::Freeze, now, reduce_motion);
            } else if prev_phase == RecorderUiPhase::Recording
                && next_phase == RecorderUiPhase::Idle
            {
                // 异常空文件停录：不播放成功庆祝，直接清理
                this.waveform_fx.clear_idle();
                this.sparks.clear();
                this.fx_timeline.clear_all();
            } else if has_pending && !frozen_wf.is_empty() {
                this.waveform_fx.freeze(&frozen_wf);
            }

            if cur_save_seq != this.last_save_seq {
                this.last_save_seq = cur_save_seq;
                if reduce_motion {
                    this.waveform_fx.clear_idle();
                    this.fx_timeline.clear_all();
                } else {
                    // 保留当前波形快照供 620ms 绿色汇聚动画使用
                    this.fx_timeline.trigger(FxEventKind::Save, now, false);
                }
            } else if cur_discard_seq != this.last_discard_seq {
                this.last_discard_seq = cur_discard_seq;
                if reduce_motion {
                    this.waveform_fx.clear_idle();
                    this.fx_timeline.clear_all();
                } else {
                    this.fx_timeline.trigger(FxEventKind::Discard, now, false);
                }
            }

            // 主题切换触发 420ms 色彩平滑过渡 + 旋转交叉淡化 + 机身淡橘光带横扫（减少动态效果时瞬间完成）
            if cur_theme != this.last_theme {
                if !reduce_motion {
                    this.theme_transition = Some((this.last_theme, now));
                    this.fx_timeline.trigger(FxEventKind::ThemeSweep, now, false);
                } else {
                    this.theme_transition = None;
                }
                this.last_theme = cur_theme;
            }

            cx.notify();
        });

        Self {
            focus_handle: cx.focus_handle(),
            store,
            on_enter_compact,
            routing_expanded: false,
            show_output_picker: false,
            show_input_picker: false,
            record_pressed: false,
            last_phase: initial_phase,
            last_fx_phase: initial_phase,
            last_save_seq: initial_save_seq,
            last_discard_seq: initial_discard_seq,
            last_control_mask: 0,
            last_theme: initial_theme,
            theme_transition: None,
            sys_meter: MeterBallistics::default(),
            mic_meter: MeterBallistics::default(),
            waveform_fx,
            fx_timeline,
            digit_roller,
            sparks: SparkSystem::default(),
            oled_wave_origin: Rc::new(Cell::new((380.0, 132.0))),
            window_visible,
            last_visual_tick: None,
            last_render_at: None,
            last_auto_height: Rc::new(Cell::new(None)),
            _fx_task: None,
            _store_sub: store_sub,
        }
    }

    /// 统一帧率受限（<=60fps）动效与收敛调度器：
    /// 驱动开机/点火/录音声控/封存/保存/主题过渡；全部收敛或窗口隐藏后立即退出，待机零动画帧。
    fn ensure_fx_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self._fx_task.is_some() {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                let delay = this
                    .read_with(cx, |view, _| {
                        let target = Duration::from_millis(FX_FRAME_INTERVAL_MS);
                        view.last_render_at
                            .map(|at| target.saturating_sub(at.elapsed()).max(Duration::from_millis(2)))
                            .unwrap_or(target)
                    })
                    .unwrap_or(Duration::from_millis(FX_FRAME_INTERVAL_MS));

                cx.background_executor().timer(delay).await;

                let keep_going = this
                    .update_in(cx, |view, window, cx| {
                        let visible = window.visibility().is_visible();
                        view.window_visible.set(visible);
                        if !visible {
                            view._fx_task = None;
                            return false;
                        }
                        let now = Instant::now();
                        let reduce_motion = cx.reduce_motion();
                        let (is_rec, saved_animating) = {
                            let s = view.store.read(cx);
                            let anim = s.last_saved_at.is_some_and(|at| {
                                at.elapsed() < Duration::from_millis(DURATION_SAVED_FEEDBACK_MS + 60)
                            });
                            (s.is_recording(), anim)
                        };

                        let theme_active = view.theme_transition.is_some_and(|(_, started)| {
                            started.elapsed() < Duration::from_millis(DURATION_THEME_MS)
                        });
                        if !theme_active {
                            view.theme_transition = None;
                        }

                        let (save_ended, discard_ended) = view.fx_timeline.prune_expired(now);
                        if (save_ended || discard_ended) && !is_rec && !view.store.read(cx).has_pending() {
                            view.waveform_fx.clear_idle();
                        }
                        view.digit_roller.prune_expired(now);

                        let meters_settling = !is_rec
                            && (!view.sys_meter.is_settled() || !view.mic_meter.is_settled());
                        let still_needed = should_request_fx_frame(
                            visible,
                            is_rec,
                            reduce_motion,
                            view.fx_timeline.is_any_active(now),
                            view.sparks.is_active(),
                            theme_active,
                            meters_settling,
                            saved_animating,
                            view.digit_roller.is_active(now),
                        );

                        cx.notify();
                        if !still_needed {
                            view._fx_task = None;
                        }
                        still_needed
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        self._fx_task = Some(task);
    }

    fn resolved_palette(&mut self, theme: ThemeMode, reduce_motion: bool) -> Palette {
        let target = Palette::for_theme(theme);
        if reduce_motion {
            self.theme_transition = None;
            return target;
        }
        let Some((from_theme, started)) = self.theme_transition else {
            return target;
        };
        let progress =
            started.elapsed().as_secs_f32() / (DURATION_THEME_MS as f32 / 1000.0);
        if progress >= 1.0 {
            self.theme_transition = None;
            target
        } else {
            Palette::lerp(
                Palette::for_theme(from_theme),
                target,
                ease_in_out_cubic(progress),
            )
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform {
            return;
        }
        // B5：Tab / Shift+Tab 在主窗口交互控件间顺序切换焦点
        if event.keystroke.key.as_str() == "tab" {
            if mods.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            cx.stop_propagation();
            return;
        }
        // 忽略系统按键长按自动连发，防止按住 Esc 击穿双按保护或按住 Enter 保存后立即误开新录音
        if event.is_held {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                // 若焦点停留在具体按钮/开关等子控件上，仅由该控件自身激活，不触发全局开始/保存录音
                if !should_handle_global_enter(self.focus_handle.is_focused(window)) {
                    return;
                }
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
                        self.focus_handle.focus(window, cx);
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduce_motion = cx.reduce_motion();
        let (
            theme,
            is_recording,
            has_pending,
            has_saved,
            saved_recently,
            format,
            has_outputs,
            mic_available,
            include_mic,
            meeting_reminder_enabled,
            copied_to_clipboard,
            elapsed_secs,
            live_bytes,
            frames_written,
            sys_level,
            mic_level,
            live_waveform,
            frozen_waveform,
            active_warnings,
            error_message,
            pending_save,
            last_result,
            esc_remaining,
            output_name,
            input_name,
            outputs,
            inputs,
            preferred_output_id,
            preferred_input_id,
            recordings_dir,
            has_custom_save_dir,
            orphan_recordings,
            orphan_discard_armed,
            discard_pending_armed,
            save_dir_error,
            update_state,
            update_banner_dismissed,
            available_update_version,
        ) = {
            let store = self.store.read(cx);
            let now = Instant::now();
            let esc_rem = if store.is_recording() {
                store.esc_detector.remaining_secs(now)
            } else {
                None
            };
            let (live_bytes, frames_written, sys_lvl, mic_lvl, wf, warns) =
                if let Some(active) = store.active.as_ref() {
                    (
                        active.metrics.bytes_written.load(Ordering::Relaxed),
                        active.metrics.frames_written.load(Ordering::Relaxed),
                        active.metrics.sys_level(),
                        active.metrics.mic_level(),
                        Some(active.metrics.waveform_snapshot()),
                        active.metrics.warnings_snapshot(),
                    )
                } else if let Some(pending) = store.pending_save.as_ref() {
                    (pending.file_size_bytes, 0, 0.0, 0.0, None, Vec::new())
                } else {
                    (0, 0, 0.0, 0.0, None, Vec::new())
                };
            let saved_recent = store.last_saved_at.is_some_and(|at| {
                at.elapsed() < Duration::from_millis(DURATION_SAVED_FEEDBACK_MS)
            });
            (
                store.theme,
                store.is_recording(),
                store.has_pending(),
                store.last_result.is_some(),
                saved_recent,
                store.format,
                !store.devices.outputs.is_empty(),
                !store.devices.inputs.is_empty(),
                store.include_mic,
                store.meeting_reminder_enabled,
                store.copied_to_clipboard,
                store.current_elapsed_secs(),
                live_bytes,
                frames_written,
                sys_lvl,
                mic_lvl,
                wf,
                store.frozen_waveform.clone(),
                warns,
                store.error_message.clone(),
                store.pending_save.clone(),
                store.last_result.clone(),
                esc_rem,
                store.current_output_name(),
                store.current_input_name(),
                store.devices.outputs.clone(),
                store.devices.inputs.clone(),
                store.preferred_output_id.clone(),
                store.preferred_input_id.clone(),
                store.recordings_dir.clone(),
                store.has_custom_save_dir(),
                store.orphan_recordings.clone(),
                store.is_discard_orphans_armed(),
                store.is_discard_pending_armed(),
                store.save_dir_error.clone(),
                store.update_state.clone(),
                store.update_banner_dismissed,
                store.available_update_version(),
            )
        };

        let p = self.resolved_palette(theme, reduce_motion);
        let oled_format = pending_save.as_ref().map(|res| res.format).unwrap_or(format);
        let mic_state = if !mic_available {
            MicChannelState::Unavailable
        } else if include_mic {
            MicChannelState::Active
        } else {
            MicChannelState::MutedByUser
        };
        let mic_active = mic_state == MicChannelState::Active;
        let last_auto_height = Rc::clone(&self.last_auto_height);

        // 基于真实 dt 推进电平弹道、亚像素波形、残影与火花粒子
        let now = Instant::now();
        let dt = self
            .last_visual_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
            .unwrap_or(0.017)
            .clamp(0.0, 0.1);
        self.last_visual_tick = Some(now);
        self.last_render_at = Some(now);

        let (save_ended, discard_ended) = self.fx_timeline.prune_expired(now);
        if (save_ended || discard_ended) && !is_recording && !has_pending {
            self.waveform_fx.clear_idle();
        }

        if is_recording {
            self.sys_meter.update(sys_level, dt);
            if mic_active {
                self.mic_meter.update(mic_level, dt);
            } else {
                self.mic_meter.update(0.0, dt);
            }
            if let Some(wf) = live_waveform.as_deref() {
                let (arrived, latest_peak, prev_smoothed) =
                    self.waveform_fx
                        .sync_recording(wf, frames_written, dt, reduce_motion);
                if arrived && !reduce_motion {
                    let (ox, oy) = self.oled_wave_origin.get();
                    self.sparks
                        .try_spawn_transient(latest_peak, prev_smoothed, ox, oy, false);
                }
            }
            self.sparks.step(dt);
        } else {
            if reduce_motion {
                self.sys_meter.reset();
                self.mic_meter.reset();
                self.sparks.clear();
            } else {
                self.sys_meter.update(0.0, dt);
                self.mic_meter.update(0.0, dt);
                self.sparks.step(dt);
            }
            if has_pending && !frozen_waveform.is_empty() {
                self.waveform_fx.freeze(&frozen_waveform);
            } else if !has_pending
                && self.fx_timeline.progress(FxEventKind::Save, now, DURATION_SAVE_CONVERGE_MS).is_none()
                && self.fx_timeline.progress(FxEventKind::Discard, now, DURATION_DISCARD_FADE_MS).is_none()
            {
                self.waveform_fx.clear_idle();
            }
        }

        let (hh, mm, ss) = format_hms_parts(elapsed_secs);
        self.digit_roller.update(&hh, &mm, &ss, now, reduce_motion);
        let timecode_snap = self.digit_roller.snapshot(now);

        let boot_t = self.fx_timeline.progress(FxEventKind::Boot, now, DURATION_BOOT_MS);
        let ignition_wave_t =
            self.fx_timeline
                .progress(FxEventKind::Ignition, now, DURATION_IGNITION_WAVE_MS);
        let ring1_t =
            self.fx_timeline
                .progress(FxEventKind::Ignition, now, DURATION_IGNITION_RING_MS);
        let ring2_t = self.fx_timeline.progress_delayed(
            FxEventKind::Ignition,
            now,
            DURATION_IGNITION_RING_DELAY_MS,
            DURATION_IGNITION_RING_MS,
        );
        let freeze_t = self
            .fx_timeline
            .progress(FxEventKind::Freeze, now, DURATION_FREEZE_MS);
        let halo_retract_t =
            self.fx_timeline
                .progress(FxEventKind::Freeze, now, DURATION_HALO_RETRACT_MS);
        let save_t = self
            .fx_timeline
            .progress(FxEventKind::Save, now, DURATION_SAVE_CONVERGE_MS);
        let discard_t =
            self.fx_timeline
                .progress(FxEventKind::Discard, now, DURATION_DISCARD_FADE_MS);
        let theme_sweep_t = self
            .fx_timeline
            .progress(FxEventKind::ThemeSweep, now, DURATION_THEME_MS);
        let routing_expand_ms = self.fx_timeline.elapsed_ms(FxEventKind::RoutingExpand, now);
        let routing_chevron_t =
            self.fx_timeline
                .progress(FxEventKind::RoutingChevron, now, DURATION_CHEVRON_MS);
        let output_picker_ms = self.fx_timeline.elapsed_ms(FxEventKind::OutputPicker, now);
        let output_chevron_t =
            self.fx_timeline
                .progress(FxEventKind::OutputChevron, now, DURATION_CHEVRON_MS);
        let input_picker_ms = self.fx_timeline.elapsed_ms(FxEventKind::InputPicker, now);
        let input_chevron_t =
            self.fx_timeline
                .progress(FxEventKind::InputChevron, now, DURATION_CHEVRON_MS);

        let sys_meter = self.sys_meter;
        let mic_meter = self.mic_meter;
        let combined_level = sys_meter.display.max(if mic_active { mic_meter.display } else { 0.0 });
        let waveform_render_state = OledWaveformRenderState {
            bars: *self.waveform_fx.bars(),
            ghost: *self.waveform_fx.ghost(),
            scroll_phase: self.waveform_fx.scroll_phase(),
            is_recording,
            is_frozen: has_pending,
            reduce_motion,
            boot_t,
            ignition_t: ignition_wave_t,
            freeze_t,
            save_t,
            discard_t,
        };
        let deck_halo_state = DeckHaloRenderState {
            bars: *self.waveform_fx.bars(),
            level: combined_level,
            is_recording,
            reduce_motion,
            ring1_t,
            ring2_t,
            ignition_t: ignition_wave_t,
            retract_t: halo_retract_t,
        };
        let sparks_snapshot = self.sparks.sparks().to_vec();
        let oled_wave_origin = Rc::clone(&self.oled_wave_origin);

        // 检查是否需要继续调度帧（严格保证待机/待保存/已保存/隐藏时零帧请求）
        let visible_now = window.visibility().is_visible();
        self.window_visible.set(visible_now);
        let meters_settling =
            !is_recording && (!self.sys_meter.is_settled() || !self.mic_meter.is_settled());
        let need_fx_loop = should_request_fx_frame(
            visible_now,
            is_recording,
            reduce_motion,
            self.fx_timeline.is_any_active(now),
            self.sparks.is_active(),
            self.theme_transition.is_some(),
            meters_settling,
            saved_recently,
            self.digit_roller.is_active(now),
        );
        if need_fx_loop {
            self.ensure_fx_task(window, cx);
        }

        // 合并当前阶段告警（设备缺失警告永不隐藏在折叠区里）
        let mut visible_warnings = active_warnings;
        if let Some(pending) = pending_save.as_ref() {
            for w in &pending.warnings {
                if !visible_warnings.contains(w) {
                    visible_warnings.push(w.clone());
                }
            }
        }
        if !has_outputs {
            let msg = "未检测到可用的系统音频输出设备，无法启动 Loopback 采集。".to_string();
            if !visible_warnings.contains(&msg) {
                visible_warnings.push(msg);
            }
        }

        let show_update_banner = should_show_update_banner(
            &update_state,
            update_banner_dismissed,
            is_recording,
            has_pending,
        );
        let update_blocked_by_audio = is_recording || has_pending;

        // 录音状态切换（任何入口触发）或可见控件结构变化导致聚焦控件消失时，自动归还焦点到根容器
        let current_phase = recorder_ui_phase(is_recording, has_pending);
        let prev_phase = self.last_phase;
        self.last_phase = current_phase;
        let control_mask: u32 = ((is_recording as u32) << 0)
            | ((has_pending as u32) << 1)
            | ((has_saved as u32) << 2)
            | (((!orphan_recordings.is_empty()) as u32) << 3)
            | ((show_update_banner as u32) << 4)
            | ((save_dir_error.is_some() as u32) << 5)
            | ((self.routing_expanded as u32) << 6)
            | ((self.show_output_picker as u32) << 7)
            | ((self.show_input_picker as u32) << 8)
            | ((has_custom_save_dir as u32) << 9);
        let mask_changed = control_mask != self.last_control_mask;
        self.last_control_mask = control_mask;

        let focused_in_root = self.focus_handle.contains_focused(window, cx);
        if should_refocus_root(prev_phase, current_phase, focused_in_root) {
            let fh = self.focus_handle.clone();
            window.defer(cx, move |window, cx| {
                fh.focus(window, cx);
            });
        } else if mask_changed {
            // 某些子控件（如横幅、选择器或默认目录按钮）卸载后需在下一帧确认焦点仍在根子树内
            let fh = self.focus_handle.clone();
            window.on_next_frame(move |window, cx| {
                if !fh.contains_focused(window, cx) {
                    fh.focus(window, cx);
                }
            });
        }

        div()
            .id("recorder-root")
            .relative()
            .track_focus(&self.focus_handle)
            .tab_stop(false)
            // 鼠标按下在捕获阶段保持焦点在根容器并阻止子控件自动抢占焦点（不阻断点击、按压态与滚轮滚动）
            .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                this.focus_handle.focus(window, cx);
                window.prevent_default();
            }))
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.chassis_bg))
            .text_color(rgb(p.text_primary))
            .font(font_ui(FontWeight::NORMAL))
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
                            .pb_3p5()
                            .gap_3()
                            // 1. 顶部精密硬件状态栏（含迷你模式、M7 主题旋转切换、刷新与托盘）
                            .child(self.render_top_rail(
                                p,
                                theme,
                                is_recording,
                                has_pending,
                                has_saved,
                                theme_sweep_t,
                                reduce_motion,
                                cx,
                            ))
                            // 1.2 启动发现的未保存遗留录音恢复条（A1 / A7）
                            .when(!orphan_recordings.is_empty(), |el| {
                                el.child(self.render_orphan_recovery_banner(
                                    p,
                                    &orphan_recordings,
                                    orphan_discard_armed,
                                    cx,
                                ))
                            })
                            // 1.5 新版本提醒与一键更新状态横幅（录音中/待保存态隐藏 Available 横幅）
                            .when(show_update_banner, |el| {
                                el.child(self.render_update_banner(
                                    p,
                                    &update_state,
                                    update_blocked_by_audio,
                                    cx,
                                ))
                            })
                            // 2. 凹陷式 OLED 实时遥测视窗（含零高度抖动双按 Esc 覆盖确认条与 M1/M2/M4/M5/M6）
                            .child(render_oled_viewport(
                                p,
                                is_recording,
                                has_pending,
                                has_saved,
                                oled_format,
                                mic_state,
                                timecode_snap,
                                live_bytes,
                                sys_meter,
                                mic_meter,
                                waveform_render_state,
                                sparks_snapshot,
                                oled_wave_origin,
                                esc_remaining,
                            ))
                            // 3. 固定高度主操作台：底层非交互光环画布 + 录音键 ↔ 原位待保存确认区无缝切换
                            .child(self.render_primary_deck(
                                p,
                                is_recording,
                                pending_save.as_ref(),
                                discard_pending_armed,
                                has_saved,
                                saved_recently,
                                deck_halo_state,
                                cx,
                            ))
                            // 4. 重要告警与错误条（常驻可见，永不隐藏在折叠面板内）
                            .when(!visible_warnings.is_empty(), |el| {
                                el.child(render_warning_strip(p, &visible_warnings))
                            })
                            .when_some(save_dir_error.as_ref(), |el, err| {
                                el.child(self.render_save_dir_error_strip(p, err, cx))
                            })
                            .when_some(error_message, |el, msg| {
                                el.child(render_error_strip(p, msg))
                            })
                            // 5. 保存成功紧凑回执（保留打开目录与复制路径，含 M5 弹入与渐进描绘对勾）
                            .when_some(last_result.as_ref(), |el, res| {
                                el.child(self.render_saved_receipt(
                                    p,
                                    res,
                                    copied_to_clipboard,
                                    saved_recently,
                                    save_t,
                                    reduce_motion,
                                    cx,
                                ))
                            })
                            // 6. 去卡片化可折叠音频路由与输出区（M8 180° 旋转箭头 + 30ms 错峰入场，零高度动画）
                            .child(self.render_routing_section(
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
                                preferred_output_id.as_deref(),
                                preferred_input_id.as_deref(),
                                &recordings_dir,
                                has_custom_save_dir,
                                routing_expand_ms,
                                routing_chevron_t,
                                output_picker_ms,
                                output_chevron_t,
                                input_picker_ms,
                                input_chevron_t,
                                reduce_motion,
                                cx,
                            ))
                            // 7. 底部机身丝印铭牌与版本号/更新检查入口
                            .child(self.render_chassis_footer(
                                p,
                                &update_state,
                                available_update_version.as_deref(),
                                cx,
                            )),
                    ),
            )
            // M7 主题切换淡橘光带横扫机身（非交互效果层）
            .when_some(theme_sweep_t, |el, t| {
                el.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            paint_theme_sweep(bounds, t, window);
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
    }
}

// ============================================================================
// 主窗口分区渲染
// ============================================================================

impl RecorderView {
    /// A1：启动时发现的未保存遗留录音恢复横幅（显示数量与总大小、一键全部保存、二次点击确认丢弃）。
    fn render_orphan_recovery_banner(
        &self,
        p: Palette,
        orphans: &[OrphanRecordingInfo],
        discard_armed: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = orphans.len();
        let total_size: u64 = orphans.iter().map(|o| o.size_bytes).sum();
        let summary = format!(
            "发现 {count} 条未保存录音（共 {}），可立即恢复至保存目录",
            format_size(total_size)
        );
        div()
            .id("orphan-recovery-banner")
            .rounded(px(RADIUS_MD))
            .bg(rgb(p.warn_bg))
            .border_1()
            .border_color(rgb(p.warn_border))
            .px_3()
            .py_2p5()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(icon(ICON_ALERT, 14.0, p.warn_fg))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font(font_ui(FontWeight::SEMIBOLD))
                            .text_size(px(TEXT_BODY))
                            .text_color(rgb(p.warn_fg))
                            .child(summary),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .id("btn-orphan-save-all")
                            .role(Role::Button)
                            .aria_label("全部保存未恢复的录音")
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .flex_1()
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .active(move |s| s.bg(rgb(p.accent_active)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.store.update(cx, |s, cx| s.save_all_orphans(cx));
                                this.focus_handle.focus(window, cx);
                            }))
                            .child(icon(ICON_CHECK, 13.0, p.on_accent_fg))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.on_accent_fg))
                                    .child("全部保存"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-orphan-discard")
                            .role(Role::Button)
                            .aria_label(if discard_armed {
                                "再次点击确认丢弃未保存录音"
                            } else {
                                "丢弃未保存录音"
                            })
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(RADIUS_SM))
                            .bg(if discard_armed {
                                rgb(p.err_bg)
                            } else {
                                rgb(p.chassis_bg)
                            })
                            .border_1()
                            .border_color(if discard_armed {
                                rgba(p.err_border)
                            } else {
                                rgb(p.grid_line).into()
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(if discard_armed {
                                    rgb(p.err_bg)
                                } else {
                                    rgb(p.panel_hover)
                                })
                            })
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let was_armed = this.store.read(cx).is_discard_orphans_armed();
                                this.store.update(cx, |s, cx| s.request_discard_orphans(cx));
                                if was_armed {
                                    this.focus_handle.focus(window, cx);
                                }
                            }))
                            .child(icon(
                                ICON_TRASH,
                                12.5,
                                if discard_armed {
                                    p.err_fg
                                } else {
                                    p.text_secondary
                                },
                            ))
                            .child(
                                div()
                                    .font(font_ui(if discard_armed {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    }))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(if discard_armed {
                                        rgb(p.err_fg)
                                    } else {
                                        rgb(p.text_secondary)
                                    })
                                    .child(if discard_armed {
                                        "再次点击确认丢弃"
                                    } else {
                                        "丢弃"
                                    }),
                            ),
                    ),
            )
    }

    /// A8：自定义保存目录不可用时的错误条（明确保留暂存文件，提供重试与保存到默认目录两个显式操作）。
    fn render_save_dir_error_strip(
        &self,
        p: Palette,
        err: &SaveDirError,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let origin = err.origin;
        let msg = format!(
            "保存目录不可用（{}）：{}。暂存录音已完整保留，未静默切换目录。",
            err.failed_dir.display(),
            err.detail
        );
        div()
            .id("save-dir-error-strip")
            .px_3()
            .py_2p5()
            .rounded(px(RADIUS_MD))
            .bg(rgb(p.err_bg))
            .border_1()
            .border_color(rgba(p.err_border))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .mt(px(1.0))
                            .font(font_mono(FontWeight::BOLD))
                            .text_size(px(TEXT_CAPTION))
                            .text_color(rgb(p.err_fg))
                            .child("ERR"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font(font_ui(FontWeight::NORMAL))
                            .text_size(px(TEXT_LABEL))
                            .text_color(rgb(p.err_fg))
                            .child(msg),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .id("btn-retry-save-dir")
                            .role(Role::Button)
                            .aria_label("重试保存到当前目录")
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .h(px(28.0))
                            .px_2p5()
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.store.update(cx, |s, cx| match origin {
                                    SaveErrorOrigin::PendingSave => s.confirm_save_pending(cx),
                                    SaveErrorOrigin::OrphanRecovery => s.save_all_orphans(cx),
                                });
                                this.focus_handle.focus(window, cx);
                            }))
                            .child(icon(ICON_REFRESH, 12.0, p.text_primary))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::MEDIUM))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.text_primary))
                                    .child("重试保存"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-fallback-default-dir")
                            .role(Role::Button)
                            .aria_label("保存到默认目录 Documents\\Recordings")
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .h(px(28.0))
                            .px_2p5()
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.accent))
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .active(move |s| s.bg(rgb(p.accent_active)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.store.update(cx, |s, cx| match origin {
                                    SaveErrorOrigin::PendingSave => {
                                        s.confirm_save_pending_to_default(cx)
                                    }
                                    SaveErrorOrigin::OrphanRecovery => {
                                        s.save_all_orphans_to_default(cx)
                                    }
                                });
                                this.focus_handle.focus(window, cx);
                            }))
                            .child(icon(ICON_FOLDER, 12.0, p.on_accent_fg))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.on_accent_fg))
                                    .child("保存到默认目录"),
                            ),
                    ),
            )
    }

    fn render_update_banner(
        &self,
        p: Palette,
        state: &UpdateState,
        blocked_by_audio: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        match state {
            UpdateState::Available(release) => {
                let release_url = release.release_url.clone();
                let skip_version = release.version.clone();
                let summary = release.summary.clone();
                let size_hint = release.asset_size.map(format_size);
                div()
                    .id("update-banner-available")
                    .rounded(px(RADIUS_MD))
                    .bg(rgb(p.panel_bg))
                    .border_1()
                    .border_color(rgba(p.accent_border))
                    .px_3()
                    .py_2p5()
                    .flex()
                    .flex_col()
                    .gap_2()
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
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded_full()
                                            .bg(rgb(p.accent)),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .font(font_mono(FontWeight::BOLD))
                                            .text_size(px(TEXT_CAPTION))
                                            .text_color(rgb(p.accent_text))
                                            .child(format!("NEW v{}", release.version)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .truncate()
                                            .font(font_ui(FontWeight::SEMIBOLD))
                                            .text_size(px(TEXT_BODY))
                                            .text_color(rgb(p.text_primary))
                                            .child(match size_hint {
                                                Some(sz) => format!("发现新版本（{sz}）"),
                                                None => "发现新版本可更新".to_string(),
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-update-banner-close")
                                    .role(Role::Button)
                                    .aria_label("收起更新提醒")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .flex_none()
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(RADIUS_SM))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .tooltip(tooltip_view(p, "本次先收起提醒"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.store
                                            .update(cx, |s, cx| s.dismiss_update_banner(cx));
                                        this.focus_handle.focus(window, cx);
                                    }))
                                    .child(icon(ICON_CLOSE, 13.0, p.text_secondary)),
                            ),
                    )
                    .when_some(summary, |el, text| {
                        el.child(
                            div()
                                .overflow_hidden()
                                .truncate()
                                .font(font_ui(FontWeight::NORMAL))
                                .text_size(px(TEXT_LABEL))
                                .text_color(rgb(p.text_secondary))
                                .child(text),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("btn-update-now")
                                    .role(Role::Button)
                                    .aria_label("一键更新到新版本")
                                    .flex_1()
                                    .h(px(30.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(if blocked_by_audio {
                                        rgb(p.chassis_bg)
                                    } else {
                                        rgb(p.accent)
                                    })
                                    .border_1()
                                    .border_color(if blocked_by_audio {
                                        rgb(p.grid_line)
                                    } else {
                                        rgb(p.accent)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1p5()
                                    .when(blocked_by_audio, |el| {
                                        el.opacity(0.65).tooltip(tooltip_view(
                                            p,
                                            "请先结束或保存当前录音后再更新",
                                        ))
                                    })
                                    .when(!blocked_by_audio, |el| {
                                        el.tab_index(0)
                                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                                            .active(move |s| s.bg(rgb(p.accent_active)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.store.update(cx, |s, cx| s.start_update(cx));
                                            }))
                                    })
                                    .child(icon(
                                        ICON_DOWNLOAD,
                                        13.0,
                                        if blocked_by_audio {
                                            p.text_muted
                                        } else {
                                            p.on_accent_fg
                                        },
                                    ))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::SEMIBOLD))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(if blocked_by_audio {
                                                rgb(p.text_muted)
                                            } else {
                                                rgb(p.on_accent_fg)
                                            })
                                            .child(if blocked_by_audio {
                                                "请先结束/保存录音"
                                            } else {
                                                "一键更新"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-update-notes")
                                    .role(Role::Button)
                                    .aria_label("查看版本更新日志")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(30.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .tooltip(tooltip_view(p, "在浏览器查看 GitHub 更新日志"))
                                    .on_click(move |_, _, _| {
                                        let _ = open_url(&release_url);
                                    })
                                    .child(icon(ICON_EXTERNAL, 12.0, p.text_secondary))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_secondary))
                                            .child("日志"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-update-skip")
                                    .role(Role::Button)
                                    .aria_label("跳过此版本更新")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(30.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .tooltip(tooltip_view(p, "不再自动提醒此版本"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let ver = skip_version.clone();
                                        this.store.update(cx, |s, cx| {
                                            s.ignore_update_version(ver, cx);
                                        });
                                        this.focus_handle.focus(window, cx);
                                    }))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_secondary))
                                            .child("跳过"),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            UpdateState::Downloading {
                release,
                downloaded,
                total,
                verifying,
            } => {
                let ratio = if *verifying {
                    1.0
                } else if *total > 0 {
                    (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let pct = (ratio * 100.0).round() as u32;
                let progress_label = if *verifying {
                    "校验 SHA-256…".to_string()
                } else if *total > 0 {
                    format!(
                        "{pct}% · {} / {}",
                        format_size(*downloaded),
                        format_size(*total)
                    )
                } else {
                    format!("已下载 {}", format_size(*downloaded))
                };

                div()
                    .id("update-banner-downloading")
                    .rounded(px(RADIUS_MD))
                    .overflow_hidden()
                    .bg(rgb(p.panel_bg))
                    .border_1()
                    .border_color(rgba(p.accent_border))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::SEMIBOLD))
                                            .text_size(px(TEXT_BODY))
                                            .text_color(rgb(p.text_primary))
                                            .child(format!("正在更新至 v{}", release.version)),
                                    )
                                    .child(
                                        div()
                                            .font(font_mono(FontWeight::NORMAL))
                                            .text_size(px(TEXT_CAPTION))
                                            .text_color(rgb(p.text_secondary))
                                            .child(progress_label),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-update-cancel")
                                    .role(Role::Button)
                                    .aria_label("取消下载更新")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(28.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store
                                            .update(cx, |s, cx| s.cancel_update_download(cx));
                                    }))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_secondary))
                                            .child("取消"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(3.0))
                            .bg(rgb(p.chassis_bg))
                            .child(div().h_full().w(gpui::relative(ratio)).bg(rgb(p.accent))),
                    )
                    .into_any_element()
            }
            UpdateState::ReadyToRestart { release, .. } => div()
                .id("update-banner-ready")
                .rounded(px(RADIUS_MD))
                .bg(rgb(p.panel_bg))
                .border_1()
                .border_color(rgba(p.accent_border))
                .px_3()
                .py_2p5()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .font(font_ui(FontWeight::SEMIBOLD))
                                .text_size(px(TEXT_BODY))
                                .text_color(rgb(p.text_primary))
                                .child(format!("v{} 已校验就绪", release.version)),
                        )
                        .child(
                            div()
                                .font(font_ui(FontWeight::NORMAL))
                                .text_size(px(TEXT_LABEL))
                                .text_color(rgb(p.text_secondary))
                                .child(if blocked_by_audio {
                                    "当前录音结束并保存后即可重启完成替换"
                                } else {
                                    "点击立即原地替换并重新启动"
                                }),
                        ),
                )
                .child(
                    div()
                        .id("btn-update-restart-now")
                        .role(Role::Button)
                        .aria_label("立即重启完成更新")
                        .flex_none()
                        .h(px(30.0))
                        .px_3()
                        .rounded(px(RADIUS_SM))
                        .bg(if blocked_by_audio {
                            rgb(p.chassis_bg)
                        } else {
                            rgb(p.accent)
                        })
                        .border_1()
                        .border_color(if blocked_by_audio {
                            rgb(p.grid_line)
                        } else {
                            rgb(p.accent)
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(blocked_by_audio, |el| el.opacity(0.6))
                        .when(!blocked_by_audio, |el| {
                            el.tab_index(0)
                                .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(p.accent_hover)))
                                .active(move |s| s.bg(rgb(p.accent_active)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.store
                                        .update(cx, |s, cx| s.confirm_restart_update(cx));
                                }))
                        })
                        .child(
                            div()
                                .font(font_ui(FontWeight::SEMIBOLD))
                                .text_size(px(TEXT_LABEL))
                                .text_color(if blocked_by_audio {
                                    rgb(p.text_muted)
                                } else {
                                    rgb(p.on_accent_fg)
                                })
                                .child("立即重启更新"),
                        ),
                )
                .into_any_element(),
            UpdateState::Restarting { version } => div()
                .id("update-banner-restarting")
                .rounded(px(RADIUS_MD))
                .bg(rgb(p.panel_bg))
                .border_1()
                .border_color(rgba(p.accent_border))
                .px_3()
                .py_2()
                .flex()
                .items_center()
                .gap_2()
                .child(icon(ICON_CHECK, 14.0, p.accent))
                .child(
                    div()
                        .font(font_ui(FontWeight::MEDIUM))
                        .text_size(px(TEXT_BODY))
                        .text_color(rgb(p.text_primary))
                        .child(format!("校验通过，正在切换至 v{version} 并重启…")),
                )
                .into_any_element(),
            UpdateState::Error {
                message,
                release,
                fallback_file,
            } => {
                let release_url = release
                    .as_ref()
                    .map(|r| r.release_url.clone())
                    .unwrap_or_else(|| RELEASES_PAGE_URL.to_string());
                let can_retry_dl = release.is_some();
                let fallback = fallback_file.clone();

                div()
                    .id("update-banner-error")
                    .rounded(px(RADIUS_MD))
                    .bg(rgb(p.err_bg))
                    .border_1()
                    .border_color(rgba(p.err_border))
                    .px_3()
                    .py_2p5()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font(font_ui(FontWeight::NORMAL))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.err_fg))
                                    .child(message.clone()),
                            )
                            .child(
                                div()
                                    .id("btn-update-err-close")
                                    .role(Role::Button)
                                    .aria_label("关闭更新错误提示")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .flex_none()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(RADIUS_SM))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgba(p.accent_tint)))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.store
                                            .update(cx, |s, cx| s.dismiss_update_banner(cx));
                                        this.focus_handle.focus(window, cx);
                                    }))
                                    .child(icon(ICON_CLOSE, 12.5, p.err_fg)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when_some(fallback, |el, file_path| {
                                el.child(
                                    div()
                                        .id("btn-update-open-fallback")
                                        .role(Role::Button)
                                        .aria_label("打开已下载更新文件")
                                        .tab_index(0)
                                        .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                        .h(px(28.0))
                                        .px_2p5()
                                        .rounded(px(RADIUS_SM))
                                        .bg(rgb(p.chassis_bg))
                                        .border_1()
                                        .border_color(rgb(p.grid_line))
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(p.panel_hover)))
                                        .on_click(move |_, _, _| {
                                            let _ = open_and_select_file(&file_path);
                                        })
                                        .child(icon(ICON_FOLDER, 12.5, p.text_primary))
                                        .child(
                                            div()
                                                .font(font_ui(FontWeight::MEDIUM))
                                                .text_size(px(TEXT_LABEL))
                                                .text_color(rgb(p.text_primary))
                                                .child("打开已下载文件"),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id("btn-update-retry")
                                    .role(Role::Button)
                                    .aria_label("重试更新")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(28.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.store.update(cx, |s, cx| {
                                            if can_retry_dl {
                                                s.start_update(cx);
                                            } else {
                                                s.check_for_updates(true, cx);
                                            }
                                        });
                                    }))
                                    .child(icon(ICON_REFRESH, 12.0, p.text_primary))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_primary))
                                            .child("重试"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-update-manual-dl")
                                    .role(Role::Button)
                                    .aria_label("前往 GitHub 下载页面")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(28.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .on_click(move |_, _, _| {
                                        let _ = open_url(&release_url);
                                    })
                                    .child(icon(ICON_EXTERNAL, 12.0, p.text_secondary))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_secondary))
                                            .child("前往下载页"),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            UpdateState::Idle | UpdateState::Checking { .. } | UpdateState::UpToDate => {
                div().into_any_element()
            }
        }
    }

    fn render_chassis_footer(
        &self,
        p: Palette,
        update_state: &UpdateState,
        available_version: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (action_label, action_color, clickable, reveal_instead_of_check) = match update_state {
            UpdateState::Checking { .. } => ("检查更新中…".to_string(), p.text_muted, false, false),
            UpdateState::UpToDate => ("已是最新".to_string(), p.success_fg, false, false),
            UpdateState::Downloading { .. } | UpdateState::Restarting { .. } => {
                ("更新中…".to_string(), p.accent_text, false, false)
            }
            UpdateState::ReadyToRestart { release, .. } => (
                format!("重启更新 v{}", release.version),
                p.accent_text,
                true,
                true,
            ),
            UpdateState::Available(release) => {
                (format!("↑ v{}", release.version), p.accent_text, true, true)
            }
            UpdateState::Idle | UpdateState::Error { .. } => {
                if let Some(ver) = available_version {
                    (format!("↑ v{ver}"), p.accent_text, true, true)
                } else {
                    ("检查更新".to_string(), p.text_muted, true, false)
                }
            }
        };

        div()
            .pt_0p5()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .font(font_mono(FontWeight::NORMAL))
                    .text_size(px(TEXT_ENGRAVING))
                    .text_color(rgb(p.text_muted))
                    .child("WIN AUDIO RECORDER · WASAPI"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .font(font_mono(FontWeight::NORMAL))
                            .text_size(px(TEXT_ENGRAVING))
                            .text_color(rgb(p.text_muted))
                            .child(format!("v{APP_VERSION}")),
                    )
                    .child(
                        div()
                            .font(font_mono(FontWeight::NORMAL))
                            .text_size(px(TEXT_ENGRAVING))
                            .text_color(rgb(p.grid_line))
                            .child("·"),
                    )
                    .child(
                        div()
                            .id("btn-footer-check-update")
                            .role(Role::Button)
                            .aria_label(if reveal_instead_of_check {
                                "显示新版本更新详情"
                            } else {
                                "检查应用更新"
                            })
                            .px_1()
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .font(font_ui(if reveal_instead_of_check {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            }))
                            .text_size(px(TEXT_ENGRAVING))
                            .text_color(rgb(action_color))
                            .when(clickable, |el| {
                                el.tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        s.bg(rgb(p.panel_bg)).text_color(rgb(p.text_primary))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.store.update(cx, |s, cx| {
                                            if reveal_instead_of_check {
                                                s.reveal_update_banner(cx);
                                            } else {
                                                s.check_for_updates(true, cx);
                                            }
                                        });
                                    }))
                            })
                            .child(action_label),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_top_rail(
        &self,
        p: Palette,
        theme: ThemeMode,
        is_recording: bool,
        has_pending: bool,
        has_saved: bool,
        theme_sweep_t: Option<f32>,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (led_color, code, label) = if is_recording {
            (p.accent, "REC", "正在录制")
        } else if has_pending {
            (OLED_SEG_AMBER, "HOLD", "待确认保存")
        } else if has_saved {
            (p.success_fg, "SAVED", "已保存")
        } else {
            (p.text_muted, "STBY", "待机就绪")
        };

        let (theme_icon, prev_theme_icon, theme_tip) = match theme {
            ThemeMode::Field => (ICON_MOON, ICON_SUN, "切换至 Obsidian 深色主题"),
            ThemeMode::Obsidian => (ICON_SUN, ICON_MOON, "切换至 Field 浅色主题"),
        };

        // M7 太阳 / 月亮图标 180° 旋转并交叉淡化
        let theme_icon_el = if let Some(t) = theme_sweep_t.filter(|_| !reduce_motion) {
            let eased = ease_out_back(t);
            let out_alpha = (1.0 - ease_out_cubic(t)).clamp(0.0, 1.0);
            let in_alpha = ease_out_cubic(t).clamp(0.0, 1.0);
            div()
                .relative()
                .w(px(15.0))
                .h(px(15.0))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(prev_theme_icon)
                                .size(px(15.0))
                                .flex_none()
                                .text_color(rgb(p.text_primary))
                                .with_transformation(
                                    Transformation::rotate(percentage(eased * 0.5))
                                        .with_alpha(out_alpha),
                                ),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(theme_icon)
                                .size(px(15.0))
                                .flex_none()
                                .text_color(rgb(p.text_primary))
                                .with_transformation(
                                    Transformation::rotate(percentage((eased - 1.0) * 0.5))
                                        .with_alpha(in_alpha),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            icon(theme_icon, 15.0, p.text_primary).into_any_element()
        };

        let status_dot = div()
            .w(px(7.5))
            .h(px(7.5))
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

        let on_enter_compact = Rc::clone(&self.on_enter_compact);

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
                            .font(font_mono(FontWeight::BOLD))
                            .text_size(px(TEXT_LABEL))
                            .text_color(if is_recording {
                                rgb(p.accent_text)
                            } else if has_pending {
                                rgb(p.hold_text)
                            } else {
                                rgb(p.text_primary)
                            })
                            .child(code),
                    )
                    .child(
                        div()
                            .text_size(px(TEXT_LABEL))
                            .text_color(rgb(p.grid_line))
                            .child("/"),
                    )
                    .child(
                        div()
                            .font(font_ui(FontWeight::NORMAL))
                            .text_size(px(TEXT_BODY))
                            .text_color(rgb(p.text_secondary))
                            .child(label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    // 迷你模式切换按钮
                    .child(
                        div()
                            .id("btn-enter-compact")
                            .role(Role::Button)
                            .aria_label("切换至迷你置顶控制条")
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .w(px(30.0))
                            .h(px(28.0))
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .tooltip(tooltip_view(p, "切换至迷你置顶控制条"))
                            .on_click(move |_, window, cx| {
                                on_enter_compact(window, cx);
                            })
                            .child(icon(ICON_COMPACT, 15.0, p.text_primary)),
                    )
                    // 主题切换按钮
                    .child(
                        div()
                            .id("btn-theme-toggle")
                            .role(Role::Button)
                            .aria_label(theme_tip)
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .w(px(30.0))
                            .h(px(28.0))
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .tooltip(tooltip_view(p, theme_tip))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.toggle_theme(cx));
                            }))
                            .child(theme_icon_el),
                    )
                    // 刷新设备按钮
                    .child(
                        div()
                            .id("btn-refresh-devices")
                            .role(Role::Button)
                            .aria_label("刷新音频设备列表")
                            .h(px(28.0))
                            .px_2()
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(is_recording, |el| el.opacity(0.45))
                            .when(!is_recording, |el| {
                                el.tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.refresh_devices(cx));
                                    }))
                            })
                            .tooltip(tooltip_view(
                                p,
                                if is_recording {
                                    "录制中已锁定音频设备"
                                } else {
                                    "刷新音频设备列表 (快捷键 R)"
                                },
                            ))
                            .child(icon(
                                ICON_REFRESH,
                                14.0,
                                if is_recording {
                                    p.text_muted
                                } else {
                                    p.text_primary
                                },
                            ))
                            .child(
                                div()
                                    .font(font_mono(FontWeight::MEDIUM))
                                    .text_size(px(TEXT_CAPTION))
                                    .text_color(if is_recording {
                                        rgb(p.text_muted)
                                    } else {
                                        rgb(p.text_secondary)
                                    })
                                    .child("R"),
                            ),
                    )
                    // 收起到托盘按钮
                    .child(
                        div()
                            .id("btn-hide-to-tray")
                            .role(Role::Button)
                            .aria_label("收起到系统托盘")
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .h(px(28.0))
                            .px_2()
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.panel_bg))
                            .border_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .tooltip(tooltip_view(p, "收起到系统托盘后台常驻"))
                            .on_click(|_, window, _| {
                                window.remove_window();
                            })
                            .child(icon(ICON_TRAY, 14.0, p.text_primary))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::NORMAL))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.text_secondary))
                                    .child("托盘"),
                            ),
                    ),
            )
    }

    /// 统一主操作台（保持约 86px 恒定高度，底层承载非交互 M2/M3/M5 光环画布，不盖住按钮或文字）。
    #[allow(clippy::too_many_arguments)]
    fn render_primary_deck(
        &self,
        p: Palette,
        is_recording: bool,
        pending: Option<&RecordingResult>,
        discard_armed: bool,
        has_saved: bool,
        saved_recently: bool,
        halo_state: DeckHaloRenderState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let halo_layer = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                paint_deck_halo(bounds, halo_state, window);
            },
        )
        .absolute()
        .inset_0();

        if let Some(res) = pending {
            return div()
                .relative()
                .min_h(px(86.0))
                .child(halo_layer)
                .child(self.render_pending_save_in_place(p, res, discard_armed, cx))
                .into_any_element();
        }

        let (left_key, left_caption) = if is_recording {
            ("2×ESC", "停止录音")
        } else {
            ("ENTER", "开始录音")
        };

        let right_caption = if is_recording {
            "点击或连按停止"
        } else if saved_recently {
            "录音已保存"
        } else if has_saved {
            "点击开始新录制"
        } else {
            "点击开始录制"
        };

        let pressed = self.record_pressed;

        div()
            .relative()
            .min_h(px(86.0))
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(halo_layer)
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
                            .font(font_ui(FontWeight::NORMAL))
                            .text_size(px(TEXT_BODY))
                            .text_color(rgb(p.text_secondary))
                            .child(left_caption),
                    ),
            )
            // 居中物理圆形录音键（环形底座 + 顶部微高光 + 底部克制阴影 + 按压下沉 + 圆点↔方块连续形变）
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
                    .shadow(tactile_well_shadows(p))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("btn-primary-transport")
                            .role(Role::Button)
                            .aria_label(if is_recording {
                                "停止录音"
                            } else {
                                "开始录音"
                            })
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .rounded_full()
                            .bg(rgb(p.accent))
                            .shadow(tactile_record_shadows(pressed))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .active(move |s| s.bg(rgb(p.accent_active)))
                            .tooltip(tooltip_view(
                                p,
                                if is_recording {
                                    "停止录音（或连按两次 Esc）"
                                } else {
                                    "开始录音（快捷键 Enter）"
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.record_pressed = true;
                                    cx.notify();
                                }),
                            )
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if this.record_pressed {
                                        this.record_pressed = false;
                                        cx.notify();
                                    }
                                }),
                            )
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if this.record_pressed {
                                        this.record_pressed = false;
                                        cx.notify();
                                    }
                                }),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.record_pressed = false;
                                this.store.update(cx, |s, cx| {
                                    if s.is_recording() {
                                        s.stop_recording(cx);
                                    } else {
                                        s.start_recording(cx);
                                    }
                                });
                                // 无论开始还是停止录音（含 Tab+Enter 激活），均立即将焦点归还根容器，防止二次 Enter/Space 误停录
                                this.focus_handle.focus(window, cx);
                            }))
                            // 按压下沉 1.5px + 微缩至 ~0.97 弹簧反馈
                            .with_spring(
                                "record-btn-tactile",
                                SpringAnimation::new(spring_tactile()).to(pressed),
                                |el, phase| {
                                    let diam = phase.interpolate_clamped(64.0_f32, 62.0_f32);
                                    let y_shift = phase.interpolate_clamped(0.0_f32, 1.5_f32);
                                    el.w(px(diam)).h(px(diam)).mt(px(y_shift))
                                },
                            )
                            // 中心白色图标：圆点(20px, r=10) ↔ 圆角方块(18px, r=3.5) 连续形变
                            .child(div().bg(rgb(0xFAF9F6)).with_spring(
                                "record-morph-glyph",
                                SpringAnimation::new(spring_morph()).to(is_recording),
                                |el, phase| {
                                    let sz = phase.interpolate_clamped(20.0_f32, 18.0_f32);
                                    let radius = phase.interpolate_clamped(10.0_f32, 3.5_f32);
                                    el.w(px(sz)).h(px(sz)).rounded(px(radius))
                                },
                            )),
                    ),
            )
            // 右侧状态提示
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .child(if saved_recently {
                        icon(ICON_CHECK, 13.5, p.success_fg).into_any_element()
                    } else {
                        div()
                            .w(px(6.5))
                            .h(px(6.5))
                            .rounded_full()
                            .bg(if is_recording {
                                rgb(p.accent)
                            } else {
                                rgb(p.grid_line)
                            })
                            .into_any_element()
                    })
                    .child(
                        div()
                            .font(font_ui(FontWeight::NORMAL))
                            .text_size(px(TEXT_BODY))
                            .text_color(if is_recording {
                                rgb(p.accent_text)
                            } else if saved_recently {
                                rgb(p.success_fg)
                            } else {
                                rgb(p.text_secondary)
                            })
                            .child(right_caption),
                    ),
            )
            .into_any_element()
    }

    /// 停录后原位切换为保存确认控制台（同高度，避免主操作区下方突兀插卡跳动，且含防连点保护与长录音二次确认删除）。
    fn render_pending_save_in_place(
        &self,
        p: Palette,
        res: &RecordingResult,
        discard_armed: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("pending-save-deck")
            .min_h(px(86.0))
            .p_3()
            .rounded(px(RADIUS_MD))
            .bg(rgb(p.panel_bg))
            .border_1()
            .border_color(rgba(p.accent_border))
            .flex()
            .flex_col()
            .justify_between()
            .gap_2p5()
            .with_animation(
                "pending-deck-enter",
                enter_animation(DURATION_PANEL_MS),
                |el, t| el.opacity(t).top(px((1.0 - t) * 4.0)),
            )
            // 顶行：标题 + 实际时长/文件大小/格式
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
                                    .bg(rgb(OLED_SEG_AMBER)),
                            )
                            .child(
                                div()
                                    .font(font_ui(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_HEADING))
                                    .text_color(rgb(p.text_primary))
                                    .child("录音已停止，是否保存？"),
                            ),
                    )
                    .child(
                        div()
                            .font(font_mono(FontWeight::MEDIUM))
                            .text_size(px(TEXT_CAPTION))
                            .text_color(rgb(p.text_secondary))
                            .child(format!(
                                "{} · {} · {}",
                                if res.duration_unknown {
                                    "时长未知".to_string()
                                } else {
                                    format_hms(res.duration_secs)
                                },
                                format_size(res.file_size_bytes),
                                format_short(res.format)
                            )),
                    ),
            )
            // 底行：高辨识度「保存录音 (ENTER)」主按钮 + 防误删「不保存」按钮（>=30s 二次点击确认）
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-confirm-save")
                            .role(Role::Button)
                            .aria_label("保存录音")
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .flex_1()
                            .h(px(38.0))
                            .px_3p5()
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.accent_hover)))
                            .active(move |s| s.bg(rgb(p.accent_active)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.store.read(cx).is_pending_action_guarded() {
                                    return;
                                }
                                this.store.update(cx, |s, cx| s.confirm_save_pending(cx));
                                if !this.store.read(cx).has_pending() {
                                    this.focus_handle.focus(window, cx);
                                }
                            }))
                            .child(icon(ICON_CHECK, 15.0, p.on_accent_fg))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_ACTION))
                                    .text_color(rgb(p.on_accent_fg))
                                    .child("保存录音"),
                            )
                            .child(
                                div()
                                    .ml_1()
                                    .px_1p5()
                                    .py(px(1.5))
                                    .rounded(px(3.0))
                                    .bg(rgba(0xFFFFFF40))
                                    .font(font_mono(FontWeight::SEMIBOLD))
                                    .text_size(px(10.0))
                                    .text_color(rgb(p.on_accent_fg))
                                    .child("ENTER"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-discard-recording")
                            .role(Role::Button)
                            .aria_label(if discard_armed {
                                "再次点击确认删除录音"
                            } else {
                                "不保存并放弃本次录音"
                            })
                            .tab_index(0)
                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                            .h(px(38.0))
                            .px_3p5()
                            .rounded(px(RADIUS_SM))
                            .bg(if discard_armed {
                                rgb(p.err_bg)
                            } else {
                                rgb(p.chassis_bg)
                            })
                            .border_1()
                            .border_color(if discard_armed {
                                rgba(p.err_border)
                            } else {
                                rgb(p.grid_line).into()
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(if discard_armed {
                                    rgb(p.err_bg)
                                } else {
                                    rgba(p.accent_tint).into()
                                })
                                .border_color(rgba(p.accent_border))
                            })
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .tooltip(tooltip_view(
                                p,
                                if discard_armed {
                                    "3 秒内再次点击将永久删除本次暂存录音"
                                } else {
                                    "放弃本次暂存录音（不写入保存目录）"
                                },
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.store.read(cx).is_pending_action_guarded() {
                                    return;
                                }
                                this.store.update(cx, |s, cx| s.request_discard_pending(cx));
                                if !this.store.read(cx).has_pending() {
                                    this.focus_handle.focus(window, cx);
                                }
                            }))
                            .child(icon(
                                ICON_TRASH,
                                14.0,
                                if discard_armed {
                                    p.err_fg
                                } else {
                                    p.text_secondary
                                },
                            ))
                            .child(
                                div()
                                    .font(font_ui(if discard_armed {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    }))
                                    .text_size(px(TEXT_BODY))
                                    .text_color(if discard_armed {
                                        rgb(p.err_fg)
                                    } else {
                                        rgb(p.text_secondary)
                                    })
                                    .child(if discard_armed {
                                        "再次点击确认删除"
                                    } else {
                                        "不保存"
                                    }),
                            ),
                    ),
            )
    }

    /// 紧凑保存完成回执（展示文件名、时长大小与快捷打开/复制，含 M5 轻弹入场与渐进对勾描绘）。
    #[allow(clippy::too_many_arguments)]
    fn render_saved_receipt(
        &self,
        p: Palette,
        res: &RecordingResult,
        copied_to_clipboard: bool,
        saved_recently: bool,
        save_t: Option<f32>,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let file_name = res
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("recording")
            .to_string();
        let full_path_str = res.path.to_string_lossy().into_owned();
        let path_for_explore = res.path.clone();

        let (receipt_opacity, receipt_top_offset, check_progress) = match save_t {
            Some(sv) if !reduce_motion => {
                let pop_t = ((sv - 0.16) / 0.42).clamp(0.0, 1.0);
                let opacity = ease_out_cubic(pop_t);
                let y_off = (1.0 - ease_out_back(pop_t)) * (-8.0);
                let chk_t = ease_out_cubic(((sv - 0.36) / 0.48).clamp(0.0, 1.0));
                (opacity, y_off, Some(chk_t))
            }
            _ => (1.0, 0.0, None),
        };

        let check_el = if let Some(prog) = check_progress {
            let fg = p.success_fg;
            div()
                .flex_none()
                .w(px(14.5))
                .h(px(14.5))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            paint_animated_checkmark(bounds, prog, fg, window);
                        },
                    )
                    .size_full(),
                )
                .into_any_element()
        } else {
            icon(ICON_CHECK, 14.5, p.success_fg).into_any_element()
        };

        div()
            .id("saved-receipt-strip")
            .px_3()
            .py_2p5()
            .rounded(px(RADIUS_MD))
            .bg(if saved_recently {
                rgb(p.success_bg)
            } else {
                rgb(p.panel_bg)
            })
            .border_1()
            .border_color(if saved_recently {
                rgb(p.success_border)
            } else {
                rgb(p.grid_line)
            })
            .opacity(receipt_opacity)
            .top(px(receipt_top_offset))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("saved-file-name")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .tooltip(tooltip_view(p, full_path_str))
                            .child(check_el)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .font(font_mono(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.text_primary))
                                    .child(file_name),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font(font_ui(FontWeight::MEDIUM))
                            .text_size(px(TEXT_CAPTION))
                            .text_color(rgb(p.success_fg))
                            .child(if copied_to_clipboard {
                                "已保存 · 路径已复制"
                            } else {
                                "已保存"
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font(font_mono(FontWeight::NORMAL))
                            .text_size(px(TEXT_CAPTION))
                            .text_color(rgb(p.text_secondary))
                            .child(format!(
                                "{} · {} · {}",
                                format_hms(res.duration_secs),
                                format_size(res.file_size_bytes),
                                format_code(res.format)
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("btn-reveal-file")
                                    .role(Role::Button)
                                    .aria_label("在资源管理器中定位已保存录音")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(28.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .tooltip(tooltip_view(p, "在资源管理器中打开并选中文件"))
                                    .on_click(move |_, _, _| {
                                        let _ = open_and_select_file(&path_for_explore);
                                    })
                                    .child(icon(ICON_FOLDER, 13.5, p.text_primary))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_primary))
                                            .child("定位文件"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-copy-path")
                                    .role(Role::Button)
                                    .aria_label("复制录音文件路径")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(28.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .tooltip(tooltip_view(p, "复制完整录音路径到剪贴板"))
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
                                        if copied_to_clipboard {
                                            p.success_fg
                                        } else {
                                            p.text_primary
                                        },
                                    ))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_primary))
                                            .child("复制路径"),
                                    ),
                            ),
                    ),
            )
            .when(!res.warnings.is_empty(), |el| {
                el.child(render_warning_strip(p, &res.warnings))
            })
    }

    /// 去卡片化可折叠音频路由区：默认折叠为一条清晰音源摘要行，展开后按 1px 细线行网格呈现全部设置（M8 180° 旋转箭头 + 30ms 错峰淡入上移 6px，不动画高度）。
    #[allow(clippy::too_many_arguments)]
    fn render_routing_section(
        &self,
        p: Palette,
        is_recording: bool,
        format: OutputFormat,
        mic_available: bool,
        include_mic: bool,
        meeting_reminder_enabled: bool,
        output_name: &str,
        input_name: &str,
        outputs: &[AudioDeviceInfo],
        inputs: &[AudioDeviceInfo],
        preferred_output_id: Option<&str>,
        preferred_input_id: Option<&str>,
        recordings_dir: &Path,
        has_custom_save_dir: bool,
        routing_expand_ms: Option<f32>,
        routing_chevron_t: Option<f32>,
        output_picker_ms: Option<f32>,
        output_chevron_t: Option<f32>,
        input_picker_ms: Option<f32>,
        input_chevron_t: Option<f32>,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mic_on = include_mic && mic_available;
        let summary_tip = format!(
            "系统输出：{output_name}\n麦克风：{input_name}\n格式：{}",
            format_code(format)
        );

        let (op0, y0) = stagger_row_motion(routing_expand_ms, 0, 5, reduce_motion);
        let (op1, y1) = stagger_row_motion(routing_expand_ms, 1, 5, reduce_motion);
        let (op2, y2) = stagger_row_motion(routing_expand_ms, 2, 5, reduce_motion);
        let (op3, y3) = stagger_row_motion(routing_expand_ms, 3, 5, reduce_motion);
        let (op4, y4) = stagger_row_motion(routing_expand_ms, 4, 5, reduce_motion);

        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .pt_1()
            .flex()
            .flex_col()
            // 折叠/展开标题与已选音源摘要行
            .child(
                div()
                    .id("btn-toggle-routing")
                    .role(Role::Button)
                    .aria_label(if self.routing_expanded {
                        "收起音频路由与输出设置"
                    } else {
                        "展开音频路由与输出设置"
                    })
                    .tab_index(0)
                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                    .h(px(38.0))
                    .px_1()
                    .rounded(px(RADIUS_SM))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor_pointer()
                    .hover(move |s| s.bg(rgb(p.panel_bg)))
                    .active(move |s| s.bg(rgb(p.panel_hover)))
                    .tooltip(tooltip_view(p, summary_tip))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let now = Instant::now();
                        let rm = cx.reduce_motion();
                        this.routing_expanded = !this.routing_expanded;
                        this.fx_timeline.trigger(FxEventKind::RoutingChevron, now, rm);
                        if this.routing_expanded {
                            this.fx_timeline.trigger(FxEventKind::RoutingExpand, now, rm);
                        } else {
                            this.show_output_picker = false;
                            this.show_input_picker = false;
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(icon(ICON_SLIDERS, 14.0, p.text_secondary))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.text_primary))
                                    .child("音频路由与输出"),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1p5()
                            .when(!self.routing_expanded, |el| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .truncate()
                                        .text_right()
                                        .font(font_ui(FontWeight::NORMAL))
                                        .text_size(px(TEXT_CAPTION))
                                        .text_color(rgb(p.text_secondary))
                                        .child(output_name.to_string()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .font(font_mono(FontWeight::MEDIUM))
                                        .text_size(px(10.5))
                                        .text_color(if mic_on {
                                            rgb(p.text_primary)
                                        } else {
                                            rgb(p.text_muted)
                                        })
                                        .child(if mic_on { "· MIC" } else { "· NO MIC" }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .font(font_mono(FontWeight::MEDIUM))
                                        .text_size(px(10.5))
                                        .text_color(rgb(p.text_muted))
                                        .child(format!("· {}", format_short(format))),
                                )
                            })
                            .when(self.routing_expanded && is_recording, |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .font(font_mono(FontWeight::SEMIBOLD))
                                        .text_size(px(10.5))
                                        .text_color(rgb(p.accent_text))
                                        .child("LOCKED"),
                                )
                            })
                            .child(rotating_chevron(
                                self.routing_expanded,
                                routing_chevron_t,
                                reduce_motion,
                                14.0,
                                p.text_secondary,
                            )),
                    ),
            )
            // 展开后的细线设置行网格（布局一次到位，仅动每行透明度与相对 top 偏移，绝不动画高度）
            .when(self.routing_expanded, |el| {
                el.child(
                    div()
                        .id("routing-expanded-body")
                        .mt_1()
                        .rounded(px(RADIUS_MD))
                        .bg(rgb(p.panel_bg))
                        .flex()
                        .flex_col()
                        .child(
                            div().opacity(op0).top(px(y0)).child(self.render_output_row(
                                p,
                                is_recording,
                                output_name,
                                outputs,
                                preferred_output_id,
                                output_picker_ms,
                                output_chevron_t,
                                reduce_motion,
                                cx,
                            )),
                        )
                        .child(
                            div().opacity(op1).top(px(y1)).child(self.render_input_row(
                                p,
                                is_recording,
                                mic_available,
                                include_mic,
                                input_name,
                                inputs,
                                preferred_input_id,
                                input_picker_ms,
                                input_chevron_t,
                                reduce_motion,
                                cx,
                            )),
                        )
                        .child(
                            div().opacity(op2).top(px(y2)).child(self.render_format_row(
                                p,
                                format,
                                is_recording,
                                cx,
                            )),
                        )
                        .child(div().opacity(op3).top(px(y3)).child(
                            self.render_meeting_reminder_row(p, meeting_reminder_enabled, cx),
                        ))
                        .child(div().opacity(op4).top(px(y4)).child(
                            self.render_save_dir_row(p, recordings_dir, has_custom_save_dir, cx),
                        )),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_output_row(
        &self,
        p: Palette,
        is_recording: bool,
        current_name: &str,
        outputs: &[AudioDeviceInfo],
        preferred_id: Option<&str>,
        picker_ms: Option<f32>,
        chevron_t: Option<f32>,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let can_expand = !is_recording && (!outputs.is_empty() || preferred_id.is_some());

        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(40.0))
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2p5()
                    .child(
                        div()
                            .w(px(80.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(icon(ICON_SPEAKER, 14.0, p.text_secondary))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::MEDIUM))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.text_secondary))
                                    .child("系统输出"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-output-picker")
                            .role(Role::Button)
                            .aria_label(format!("选择系统输出设备，当前：{current_name}"))
                            .flex_1()
                            .min_w_0()
                            .h(px(30.0))
                            .px_2p5()
                            .rounded(px(RADIUS_SM))
                            .bg(rgb(p.chassis_bg))
                            .border_1()
                            .border_color(if self.show_output_picker && can_expand {
                                rgb(p.accent)
                            } else {
                                rgb(p.grid_line)
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .tooltip(tooltip_view(p, current_name.to_string()))
                            .when(can_expand, |el| {
                                el.tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .cursor_pointer()
                                    .hover(move |s| s.border_color(rgb(p.text_secondary)))
                                    .active(move |s| s.bg(rgb(p.panel_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let now = Instant::now();
                                        let rm = cx.reduce_motion();
                                        this.show_output_picker = !this.show_output_picker;
                                        this.fx_timeline.trigger(FxEventKind::OutputChevron, now, rm);
                                        if this.show_output_picker {
                                            this.fx_timeline.trigger(FxEventKind::OutputPicker, now, rm);
                                        }
                                        if this.show_input_picker {
                                            this.show_input_picker = false;
                                            this.fx_timeline.trigger(FxEventKind::InputChevron, now, rm);
                                        }
                                        cx.notify();
                                    }))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .font(font_ui(FontWeight::NORMAL))
                                    .text_size(px(TEXT_BODY))
                                    .text_color(if is_recording {
                                        rgb(p.text_muted)
                                    } else {
                                        rgb(p.text_primary)
                                    })
                                    .child(current_name.to_string()),
                            )
                            .when(can_expand, |el| {
                                el.child(rotating_chevron(
                                    self.show_output_picker,
                                    chevron_t,
                                    reduce_motion,
                                    13.0,
                                    p.text_secondary,
                                ))
                            }),
                    ),
            )
            .when(self.show_output_picker && can_expand, |el| {
                el.child(self.render_device_list(
                    p,
                    outputs,
                    preferred_id,
                    true,
                    picker_ms,
                    reduce_motion,
                    cx,
                ))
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
        inputs: &[AudioDeviceInfo],
        preferred_id: Option<&str>,
        picker_ms: Option<f32>,
        chevron_t: Option<f32>,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mic_on = include_mic && has_inputs;
        let can_expand = !is_recording && mic_on && (!inputs.is_empty() || preferred_id.is_some());

        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(40.0))
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2p5()
                    .child(
                        div()
                            .w(px(80.0))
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
                                    .font(font_ui(FontWeight::MEDIUM))
                                    .text_size(px(TEXT_LABEL))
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
                                    .role(Role::Button)
                                    .aria_label(format!("选择麦克风设备，当前：{current_name}"))
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(30.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(if self.show_input_picker && can_expand {
                                        rgb(p.accent)
                                    } else {
                                        rgb(p.grid_line)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1p5()
                                    .tooltip(tooltip_view(p, current_name.to_string()))
                                    .when(can_expand, |el| {
                                        el.tab_index(0)
                                            .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                            .cursor_pointer()
                                            .hover(move |s| s.border_color(rgb(p.text_secondary)))
                                            .active(move |s| s.bg(rgb(p.panel_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let now = Instant::now();
                                                let rm = cx.reduce_motion();
                                                this.show_input_picker = !this.show_input_picker;
                                                this.fx_timeline.trigger(FxEventKind::InputChevron, now, rm);
                                                if this.show_input_picker {
                                                    this.fx_timeline.trigger(FxEventKind::InputPicker, now, rm);
                                                }
                                                if this.show_output_picker {
                                                    this.show_output_picker = false;
                                                    this.fx_timeline.trigger(FxEventKind::OutputChevron, now, rm);
                                                }
                                                cx.notify();
                                            }))
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .truncate()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_BODY))
                                            .text_color(if mic_on && !is_recording {
                                                rgb(p.text_primary)
                                            } else {
                                                rgb(p.text_muted)
                                            })
                                            .child(current_name.to_string()),
                                    )
                                    .when(can_expand, |el| {
                                        el.child(rotating_chevron(
                                            self.show_input_picker,
                                            chevron_t,
                                            reduce_motion,
                                            13.0,
                                            p.text_secondary,
                                        ))
                                    }),
                            )
                            .child(hardware_toggle(
                                p,
                                "btn-toggle-mic",
                                "开启或关闭麦克风混录",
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
                el.child(self.render_device_list(
                    p,
                    inputs,
                    preferred_id,
                    false,
                    picker_ms,
                    reduce_motion,
                    cx,
                ))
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
            .h(px(42.0))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2p5()
            .child(
                div()
                    .w(px(80.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(icon(ICON_SLIDERS, 14.0, p.text_secondary))
                    .child(
                        div()
                            .font(font_ui(FontWeight::MEDIUM))
                            .text_size(px(TEXT_LABEL))
                            .text_color(rgb(p.text_secondary))
                            .child("输出格式"),
                    ),
            )
            .child(format_segmented_control(
                p,
                format,
                is_recording,
                cx.listener(|this, _, _, cx| {
                    this.store
                        .update(cx, |s, cx| s.set_format(OutputFormat::Mp3, cx));
                }),
                cx.listener(|this, _, _, cx| {
                    this.store
                        .update(cx, |s, cx| s.set_format(OutputFormat::Wav, cx));
                }),
            ))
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
            .h(px(40.0))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2p5()
            .child(
                div()
                    .w(px(80.0))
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
                            .font(font_ui(FontWeight::MEDIUM))
                            .text_size(px(TEXT_LABEL))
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
                            .font(font_ui(FontWeight::NORMAL))
                            .text_size(px(TEXT_LABEL))
                            .text_color(if enabled {
                                rgb(p.text_secondary)
                            } else {
                                rgb(p.text_muted)
                            })
                            .child(if enabled {
                                "检测到会议自动弹窗提醒"
                            } else {
                                "已暂停自动会议检测"
                            }),
                    )
                    .child(hardware_toggle(
                        p,
                        "btn-toggle-meeting-reminder",
                        "开启或关闭会议开始自动提醒",
                        enabled,
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.toggle_meeting_reminder(cx));
                        }),
                    )),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_device_list(
        &self,
        p: Palette,
        list: &[AudioDeviceInfo],
        preferred_id: Option<&str>,
        is_output: bool,
        picker_ms: Option<f32>,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let follow_selected = preferred_id.is_none();
        let default_label = list
            .iter()
            .find(|d| d.is_default)
            .map(|d| format!("跟随系统默认（{}）", d.name))
            .unwrap_or_else(|| "跟随系统默认".to_string());
        let total_rows = 1 + list.len();
        let (op_auto, y_auto) = stagger_row_motion(picker_ms, 0, total_rows, reduce_motion);

        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .bg(rgb(p.chassis_bg))
            .px_2()
            .py_1p5()
            .flex()
            .flex_col()
            .gap(px(2.0))
            // 首位固定提供「跟随系统默认」选项（区分跟随默认与锁定具体设备）
            .child(
                div()
                    .id(SharedString::from(if is_output {
                        "out-dev-follow-default"
                    } else {
                        "in-dev-follow-default"
                    }))
                    .role(Role::Button)
                    .aria_label(default_label.clone())
                    .tab_index(0)
                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                    .opacity(op_auto)
                    .top(px(y_auto))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(RADIUS_SM))
                    .cursor_pointer()
                    .bg(if follow_selected {
                        rgb(p.panel_bg)
                    } else {
                        rgb(p.chassis_bg)
                    })
                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                    .active(move |s| s.bg(rgb(p.well_bg)))
                    .tooltip(tooltip_view(
                        p,
                        "录音期间自动跟随 Windows 默认设备切换",
                    ))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.store.update(cx, |s, cx| {
                            if is_output {
                                s.select_output(None, cx);
                            } else {
                                s.select_input(None, cx);
                            }
                        });
                        if is_output {
                            this.show_output_picker = false;
                            this.fx_timeline
                                .trigger(FxEventKind::OutputChevron, Instant::now(), cx.reduce_motion());
                        } else {
                            this.show_input_picker = false;
                            this.fx_timeline
                                .trigger(FxEventKind::InputChevron, Instant::now(), cx.reduce_motion());
                        }
                        this.focus_handle.focus(window, cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(if follow_selected {
                                icon(ICON_CHECK, 12.5, p.accent_text).into_any_element()
                            } else {
                                div().w(px(12.5)).h(px(12.5)).flex_none().into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .font(font_ui(if follow_selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    }))
                                    .text_size(px(TEXT_BODY))
                                    .text_color(rgb(p.text_primary))
                                    .child(default_label),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font(font_mono(FontWeight::MEDIUM))
                            .text_size(px(10.0))
                            .text_color(rgb(p.text_muted))
                            .child("AUTO"),
                    ),
            )
            .children(list.iter().enumerate().map(|(idx, dev)| {
                let is_selected = preferred_id == Some(dev.id.as_str());
                let dev_id = dev.id.clone();
                let full_name = dev.name.clone();
                let (op_row, y_row) =
                    stagger_row_motion(picker_ms, idx + 1, total_rows, reduce_motion);
                div()
                    .id(SharedString::from(format!(
                        "{}-dev-{}",
                        if is_output { "out" } else { "in" },
                        idx
                    )))
                    .role(Role::Button)
                    .aria_label(full_name.clone())
                    .tab_index(0)
                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                    .opacity(op_row)
                    .top(px(y_row))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(RADIUS_SM))
                    .cursor_pointer()
                    .bg(if is_selected {
                        rgb(p.panel_bg)
                    } else {
                        rgb(p.chassis_bg)
                    })
                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                    .active(move |s| s.bg(rgb(p.well_bg)))
                    .tooltip(tooltip_view(p, full_name))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let id_clone = dev_id.clone();
                        this.store.update(cx, |s, cx| {
                            if is_output {
                                s.select_output(Some(id_clone), cx);
                            } else {
                                s.select_input(Some(id_clone), cx);
                            }
                        });
                        if is_output {
                            this.show_output_picker = false;
                            this.fx_timeline
                                .trigger(FxEventKind::OutputChevron, Instant::now(), cx.reduce_motion());
                        } else {
                            this.show_input_picker = false;
                            this.fx_timeline
                                .trigger(FxEventKind::InputChevron, Instant::now(), cx.reduce_motion());
                        }
                        this.focus_handle.focus(window, cx);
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
                                icon(ICON_CHECK, 12.5, p.accent_text).into_any_element()
                            } else {
                                div().w(px(12.5)).h(px(12.5)).flex_none().into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .font(font_ui(if is_selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    }))
                                    .text_size(px(TEXT_BODY))
                                    .text_color(rgb(p.text_primary))
                                    .child(dev.name.clone()),
                            ),
                    )
                    .when(dev.is_default, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .font(font_mono(FontWeight::MEDIUM))
                                .text_size(px(10.0))
                                .text_color(rgb(p.text_muted))
                                .child("DEF"),
                        )
                    })
            }))
    }

    fn render_save_dir_row(
        &self,
        p: Palette,
        recordings_dir: &Path,
        has_custom_save_dir: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let dir_to_open = recordings_dir.to_path_buf();
        let dir_text = recordings_dir.to_string_lossy().into_owned();
        div()
            .border_t_1()
            .border_color(rgb(p.grid_line))
            .min_h(px(40.0))
            .px_3()
            .py_1p5()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .w(px(80.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(icon(ICON_FOLDER, 14.0, p.text_secondary))
                    .child(
                        div()
                            .font(font_ui(FontWeight::MEDIUM))
                            .text_size(px(TEXT_LABEL))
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
                    .gap_1p5()
                    .child(
                        div()
                            .id("save-dir-path")
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .truncate()
                            .font(font_mono(FontWeight::NORMAL))
                            .text_size(px(TEXT_CAPTION))
                            .text_color(rgb(p.text_muted))
                            .tooltip(tooltip_view(p, dir_text.clone()))
                            .child(dir_text),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("btn-open-folder")
                                    .role(Role::Button)
                                    .aria_label("打开录音保存目录")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .tooltip(tooltip_view(p, "打开当前录音保存目录"))
                                    .on_click(move |_, _, _| {
                                        let _ = open_folder(&dir_to_open);
                                    })
                                    .child(icon(ICON_EXTERNAL, 12.0, p.text_primary))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_CAPTION))
                                            .text_color(rgb(p.text_primary))
                                            .child("打开"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-change-folder")
                                    .role(Role::Button)
                                    .aria_label("更改录音保存目录")
                                    .tab_index(0)
                                    .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(p.chassis_bg))
                                    .border_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(p.panel_hover)))
                                    .active(move |s| s.bg(rgb(p.well_bg)))
                                    .tooltip(tooltip_view(p, "选择自定义录音保存文件夹"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let receiver = cx.prompt_for_paths(PathPromptOptions {
                                            files: false,
                                            directories: true,
                                            multiple: false,
                                            prompt: Some("选择录音保存目录".into()),
                                        });
                                        let store = this.store.clone();
                                        cx.spawn(async move |_, cx| {
                                            if let Ok(Ok(Some(paths))) = receiver.await
                                                && let Some(dir) = paths.into_iter().next()
                                            {
                                                let _ = store.update(cx, |s, cx| {
                                                    s.set_custom_save_dir(dir, cx);
                                                });
                                            }
                                        })
                                        .detach();
                                    }))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_CAPTION))
                                            .text_color(rgb(p.text_primary))
                                            .child("更改"),
                                    ),
                            )
                            .when(has_custom_save_dir, |el| {
                                el.child(
                                    div()
                                        .id("btn-reset-folder")
                                        .role(Role::Button)
                                        .aria_label("恢复默认保存目录")
                                        .tab_index(0)
                                        .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                        .h(px(26.0))
                                        .px_2()
                                        .rounded(px(RADIUS_SM))
                                        .bg(rgb(p.chassis_bg))
                                        .border_1()
                                        .border_color(rgb(p.grid_line))
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(p.panel_hover)))
                                        .active(move |s| s.bg(rgb(p.well_bg)))
                                        .tooltip(tooltip_view(
                                            p,
                                            "恢复默认保存目录（Documents\\Recordings）",
                                        ))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.store.update(cx, |s, cx| {
                                                s.reset_save_dir_to_default(cx);
                                            });
                                            this.focus_handle.focus(window, cx);
                                        }))
                                        .child(
                                            div()
                                                .font(font_ui(FontWeight::NORMAL))
                                                .text_size(px(TEXT_CAPTION))
                                                .text_color(rgb(p.text_secondary))
                                                .child("默认"),
                                        ),
                                )
                            }),
                    ),
            )
    }
}

/// M8 旋转 180° 的展开/折叠箭头（基于 `Transformation::rotate`，遵守 `reduce_motion`）。
fn rotating_chevron(
    expanded: bool,
    anim_t: Option<f32>,
    reduce_motion: bool,
    sz: f32,
    color_hex: u32,
) -> impl IntoElement {
    let turns = if reduce_motion {
        if expanded { 0.5 } else { 0.0 }
    } else if let Some(t) = anim_t {
        let eased = ease_out_cubic(t);
        if expanded {
            eased * 0.5
        } else {
            (1.0 - eased) * 0.5
        }
    } else if expanded {
        0.5
    } else {
        0.0
    };
    svg()
        .path(ICON_CHEVRON_DOWN)
        .size(px(sz))
        .flex_none()
        .text_color(rgb(color_hex))
        .with_transformation(Transformation::rotate(percentage(turns)))
}

pub(crate) fn new_compact_view(
    store: Entity<RecorderStore>,
    on_expand_main: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
    window: &mut Window,
    cx: &mut Context<CompactRecorderView>,
) -> CompactRecorderView {
    CompactRecorderView::new(store, on_expand_main, window, cx)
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
    use crate::ui::icons::EMBEDDED_ICONS;
    use gpui::AssetSource;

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
    fn test_embedded_svg_assets_and_theme_palette_lerp() {
        let assets = EmbeddedAssets;
        let listed = assets.list("icons").unwrap();
        assert_eq!(listed.len(), EMBEDDED_ICONS.len());
        for (path, _) in EMBEDDED_ICONS {
            let data = assets.load(path).unwrap().expect("icon bytes missing");
            let text = std::str::from_utf8(&data).unwrap();
            assert!(text.starts_with("<svg ") && text.ends_with("</svg>"));
        }
        assert!(assets.load("icons/nonexistent.svg").unwrap().is_none());

        let field = Palette::for_theme(ThemeMode::Field);
        let dark = Palette::for_theme(ThemeMode::Obsidian);
        assert_eq!(ThemeMode::Field.toggle(), ThemeMode::Obsidian);
        assert_eq!(ThemeMode::Obsidian.toggle(), ThemeMode::Field);
        assert_eq!(field.chassis_bg, 0xECEBE6);
        assert_eq!(dark.chassis_bg, 0x16171A);
        assert_eq!(field.accent, 0xFF4D00);
        assert_eq!(Palette::lerp(field, dark, 0.0), field);
        assert_eq!(Palette::lerp(field, dark, 1.0), dark);
        let mid = Palette::lerp(field, dark, 0.5);
        assert_ne!(mid.chassis_bg, field.chassis_bg);
        assert_ne!(mid.chassis_bg, dark.chassis_bg);
    }

    #[test]
    fn test_update_banner_hidden_while_recording_or_pending() {
        let rel = crate::updater::ReleaseInfo::mock_for_test();
        let avail = UpdateState::Available(rel.clone());
        assert!(should_show_update_banner(&avail, false, false, false));
        assert!(!should_show_update_banner(&avail, false, true, false));
        assert!(!should_show_update_banner(&avail, false, false, true));
        assert!(!should_show_update_banner(&avail, true, false, false));

        // 已触发下载或错误态仍可见
        let dl = UpdateState::Downloading {
            release: rel,
            downloaded: 100,
            total: 1000,
            verifying: false,
        };
        assert!(should_show_update_banner(&dl, false, true, false));
        assert!(!should_show_update_banner(&UpdateState::Idle, false, false, false));
    }

    #[test]
    fn test_global_enter_only_when_root_focused() {
        assert!(should_handle_global_enter(true));
        assert!(!should_handle_global_enter(false));
    }

    #[test]
    fn test_recorder_phase_and_refocus_root_rules() {
        assert_eq!(recorder_ui_phase(false, false), RecorderUiPhase::Idle);
        assert_eq!(recorder_ui_phase(true, false), RecorderUiPhase::Recording);
        assert_eq!(recorder_ui_phase(false, true), RecorderUiPhase::PendingSave);

        // 同阶段且焦点仍在根子树内：不干扰 Tab 焦点
        assert!(!should_refocus_root(
            RecorderUiPhase::Idle,
            RecorderUiPhase::Idle,
            true
        ));
        // 任意状态切换（开始、停录、保存/丢弃）：必须归还根焦点
        assert!(should_refocus_root(
            RecorderUiPhase::Idle,
            RecorderUiPhase::Recording,
            true
        ));
        assert!(should_refocus_root(
            RecorderUiPhase::Recording,
            RecorderUiPhase::PendingSave,
            true
        ));
        assert!(should_refocus_root(
            RecorderUiPhase::PendingSave,
            RecorderUiPhase::Idle,
            true
        ));
        // 聚焦控件消失导致焦点脱离根子树：必须归还根焦点
        assert!(should_refocus_root(
            RecorderUiPhase::Idle,
            RecorderUiPhase::Idle,
            false
        ));
    }
}
