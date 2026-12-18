pub(crate) mod compact;
pub(crate) mod components;
pub(crate) mod display;
pub(crate) mod icons;
pub(crate) mod motion;
pub(crate) mod tokens;

use crate::audio::{AudioDeviceInfo, OutputFormat, RecordingResult};
use crate::platform::{
    format_hms, format_size, open_and_select_file, open_folder, open_url,
};
use crate::state::{RecorderStore, ThemeMode, UpdateState};
use crate::updater::RELEASES_PAGE_URL;
use compact::CompactRecorderView;
use components::{
    format_code, format_short, format_segmented_control, hardware_toggle, keycap,
    render_error_strip, render_warning_strip, tooltip_view,
};
use display::{MicChannelState, render_oled_viewport};
use icons::{
    ICON_BELL, ICON_BELL_OFF, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_UP, ICON_CLOSE,
    ICON_COMPACT, ICON_COPY, ICON_DOWNLOAD, ICON_EXTERNAL, ICON_FOLDER, ICON_MIC, ICON_MIC_OFF,
    ICON_MOON, ICON_REFRESH, ICON_SLIDERS, ICON_SPEAKER, ICON_SUN, ICON_TRASH, ICON_TRAY, icon,
};
use motion::{
    DURATION_PANEL_MS, DURATION_SAVED_FEEDBACK_MS, DURATION_STATE_MS, DURATION_THEME_MS,
    MeterBallistics, WaveformSmoother, ease_in_out_cubic, enter_animation,
    recording_pulse_animation, spring_morph, spring_tactile,
};
use tokens::{
    OLED_SEG_AMBER, Palette, RADIUS_MD, RADIUS_SM, TEXT_ACTION, TEXT_BODY, TEXT_CAPTION,
    TEXT_ENGRAVING, TEXT_HEADING, TEXT_LABEL, font_mono, font_ui, tactile_record_shadows,
    tactile_well_shadows,
};

pub use compact::{COMPACT_SCREEN_MARGIN, COMPACT_WINDOW_HEIGHT, COMPACT_WINDOW_WIDTH};
pub use icons::EmbeddedAssets;

use gpui::{
    AnimationExt as _, Bounds, Context, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    Pixels, Render, SharedString, SpringAnimation, Subscription, Task, Window, div, prelude::*, px,
    rgb, rgba, size,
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

/// 主窗口视图（绑定 App 级 RecorderStore，销毁主窗口或切换迷你模式均不丢失录音状态）。
pub struct RecorderView {
    pub focus_handle: FocusHandle,
    store: Entity<RecorderStore>,
    on_enter_compact: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
    routing_expanded: bool,
    show_output_picker: bool,
    show_input_picker: bool,
    record_pressed: bool,
    last_theme: ThemeMode,
    theme_transition: Option<(ThemeMode, Instant)>,
    sys_meter: MeterBallistics,
    mic_meter: MeterBallistics,
    waveform: WaveformSmoother,
    last_visual_tick: Option<Instant>,
    last_auto_height: Rc<Cell<Option<f32>>>,
    _settle_task: Option<Task<()>>,
    _store_sub: Subscription,
}

impl RecorderView {
    pub fn new(
        store: Entity<RecorderStore>,
        on_enter_compact: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_theme = store.read(cx).theme;
        let initial_frozen = store.read(cx).frozen_waveform.clone();
        let mut waveform = WaveformSmoother::default();
        if !initial_frozen.is_empty() {
            waveform.freeze(&initial_frozen);
        }

        let store_sub = cx.observe(&store, |this, store, cx| {
            let (is_rec, has_pending, cur_theme, frozen_wf, saved_recent) = {
                let s = store.read(cx);
                let recent = s
                    .last_saved_at
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(DURATION_SAVED_FEEDBACK_MS + 100));
                (
                    s.is_recording(),
                    s.has_pending(),
                    s.theme,
                    s.frozen_waveform.clone(),
                    recent,
                )
            };

            if is_rec {
                this.show_output_picker = false;
                this.show_input_picker = false;
            }
            if has_pending && !frozen_wf.is_empty() {
                this.waveform.freeze(&frozen_wf);
            }

            // 主题切换触发 200ms 平滑色彩过渡（系统减少动态效果开启时瞬间完成）
            if cur_theme != this.last_theme {
                if !cx.reduce_motion() {
                    this.theme_transition = Some((this.last_theme, Instant::now()));
                } else {
                    this.theme_transition = None;
                }
                this.last_theme = cur_theme;
                this.ensure_settle_task(cx);
            }

            // 停录/保存完成后若有未归位的电平或波形，启动自动收敛任务，收敛后即停止
            if !is_rec
                && (!this.sys_meter.is_settled()
                    || !this.mic_meter.is_settled()
                    || (!has_pending && !this.waveform.is_settled())
                    || saved_recent)
            {
                this.ensure_settle_task(cx);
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
            last_theme: initial_theme,
            theme_transition: None,
            sys_meter: MeterBallistics::default(),
            mic_meter: MeterBallistics::default(),
            waveform,
            last_visual_tick: None,
            last_auto_height: Rc::new(Cell::new(None)),
            _settle_task: None,
            _store_sub: store_sub,
        }
    }

    /// 轻量收敛任务：驱动主题过渡、停录电平回落、保存后波形回归待机；全部收敛后立即退出，待机零耗电。
    fn ensure_settle_task(&mut self, cx: &mut Context<Self>) {
        if self._settle_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        let (is_rec, has_pending, saved_animating) = {
                            let s = view.store.read(cx);
                            let anim = s.last_saved_at.is_some_and(|at| {
                                at.elapsed() < Duration::from_millis(DURATION_SAVED_FEEDBACK_MS + 80)
                            });
                            (s.is_recording(), s.has_pending(), anim)
                        };

                        let theme_active = view.theme_transition.is_some_and(|(_, started)| {
                            started.elapsed() < Duration::from_millis(DURATION_THEME_MS)
                        });
                        if !theme_active {
                            view.theme_transition = None;
                        }

                        let meters_active =
                            !is_rec && (!view.sys_meter.is_settled() || !view.mic_meter.is_settled());
                        let wave_decay_active =
                            !is_rec && !has_pending && !view.waveform.is_settled();

                        cx.notify();
                        let still_needed =
                            theme_active || meters_active || wave_decay_active || saved_animating;
                        if !still_needed {
                            view._settle_task = None;
                        }
                        still_needed
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        self._settle_task = Some(task);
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
            selected_output_id,
            selected_input_id,
            recordings_dir,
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
            let (live_bytes, sys_lvl, mic_lvl, wf, warns) =
                if let Some(active) = store.active.as_ref() {
                    (
                        active.metrics.bytes_written.load(Ordering::Relaxed),
                        active.metrics.sys_level(),
                        active.metrics.mic_level(),
                        Some(active.metrics.waveform_snapshot()),
                        active.metrics.warnings_snapshot(),
                    )
                } else if let Some(pending) = store.pending_save.as_ref() {
                    (pending.file_size_bytes, 0.0, 0.0, None, Vec::new())
                } else {
                    (0, 0.0, 0.0, None, Vec::new())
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
                store.selected_output_id.clone(),
                store.selected_input_id.clone(),
                store.recordings_dir.clone(),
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

        // 基于真实 dt 推进电平弹道与波形插值（停录后电平自然回落、波形冻结；保存后波形平滑回基线）
        let now = Instant::now();
        let dt = self
            .last_visual_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
            .unwrap_or(0.033);
        self.last_visual_tick = Some(now);

        if is_recording {
            self.sys_meter.update(sys_level, dt);
            if mic_active {
                self.mic_meter.update(mic_level, dt);
            } else {
                self.mic_meter.update(0.0, dt);
            }
            if let Some(wf) = live_waveform.as_deref() {
                self.waveform.update_live(wf, dt, reduce_motion);
            }
        } else {
            if reduce_motion {
                self.sys_meter.reset();
                self.mic_meter.reset();
            } else {
                self.sys_meter.update(0.0, dt);
                self.mic_meter.update(0.0, dt);
            }
            if has_pending {
                if !frozen_waveform.is_empty() {
                    self.waveform.freeze(&frozen_waveform);
                }
            } else {
                self.waveform.decay_to_idle(dt, reduce_motion);
            }
        }

        let sys_meter = self.sys_meter;
        let mic_meter = self.mic_meter;
        let display_waveform = self.waveform.values().to_vec();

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

        let show_update_banner = !update_banner_dismissed
            && matches!(
                update_state,
                UpdateState::Available(_)
                    | UpdateState::Downloading { .. }
                    | UpdateState::ReadyToRestart { .. }
                    | UpdateState::Restarting { .. }
                    | UpdateState::Error { .. }
            );
        let update_blocked_by_audio = is_recording || has_pending;

        div()
            .id("recorder-root")
            .track_focus(&self.focus_handle)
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
                            // 1. 顶部精密硬件状态栏（含迷你模式、主题切换、刷新与托盘）
                            .child(self.render_top_rail(
                                p,
                                theme,
                                is_recording,
                                has_pending,
                                has_saved,
                                cx,
                            ))
                            // 1.5 新版本提醒与一键更新状态横幅
                            .when(show_update_banner, |el| {
                                el.child(self.render_update_banner(
                                    p,
                                    &update_state,
                                    update_blocked_by_audio,
                                    cx,
                                ))
                            })
                            // 2. 凹陷式 OLED 实时遥测视窗（含零高度抖动双按 Esc 覆盖确认条）
                            .child(render_oled_viewport(
                                p,
                                is_recording,
                                has_pending,
                                has_saved,
                                oled_format,
                                mic_state,
                                elapsed_secs,
                                live_bytes,
                                sys_meter,
                                mic_meter,
                                &display_waveform,
                                esc_remaining,
                            ))
                            // 3. 固定高度主操作台：录音键 ↔ 原位待保存确认区无缝切换，避免页面高度跳动
                            .child(self.render_primary_deck(
                                p,
                                is_recording,
                                pending_save.as_ref(),
                                has_saved,
                                saved_recently,
                                cx,
                            ))
                            // 4. 重要告警与错误条（常驻可见，永不隐藏在折叠面板内）
                            .when(!visible_warnings.is_empty(), |el| {
                                el.child(render_warning_strip(p, &visible_warnings))
                            })
                            .when_some(error_message, |el, msg| {
                                el.child(render_error_strip(p, msg))
                            })
                            // 5. 保存成功紧凑回执（保留打开目录与复制路径，且不阻碍再次开始录音）
                            .when_some(last_result.as_ref(), |el, res| {
                                el.child(self.render_saved_receipt(
                                    p,
                                    res,
                                    copied_to_clipboard,
                                    saved_recently,
                                    cx,
                                ))
                            })
                            // 6. 去卡片化可折叠音频路由与输出区（默认折叠但清晰显示已选音源）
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
                                selected_output_id.as_deref(),
                                selected_input_id.as_deref(),
                                &recordings_dir,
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
    }
}

// ============================================================================
// 主窗口分区渲染
// ============================================================================

impl RecorderView {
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
                                            .text_color(rgb(p.accent))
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
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store
                                            .update(cx, |s, cx| s.dismiss_update_banner(cx));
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
                                        el.cursor_pointer()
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
                                            0xFAF9F6
                                        },
                                    ))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::SEMIBOLD))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(if blocked_by_audio {
                                                rgb(p.text_muted)
                                            } else {
                                                rgb(0xFAF9F6)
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
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let ver = skip_version.clone();
                                        this.store.update(cx, |s, cx| {
                                            s.ignore_update_version(ver, cx);
                                        });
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
                            el.cursor_pointer()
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
                                    rgb(0xFAF9F6)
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
                                    .flex_none()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(RADIUS_SM))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgba(p.accent_tint)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store
                                            .update(cx, |s, cx| s.dismiss_update_banner(cx));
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
                ("更新中…".to_string(), p.accent, false, false)
            }
            UpdateState::ReadyToRestart { release, .. } => {
                (format!("重启更新 v{}", release.version), p.accent, true, true)
            }
            UpdateState::Available(release) => {
                (format!("↑ v{}", release.version), p.accent, true, true)
            }
            UpdateState::Idle | UpdateState::Error { .. } => {
                if let Some(ver) = available_version {
                    (format!("↑ v{ver}"), p.accent, true, true)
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
                                el.cursor_pointer()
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
            (p.accent, "REC", "正在录制")
        } else if has_pending {
            (OLED_SEG_AMBER, "HOLD", "待确认保存")
        } else if has_saved {
            (p.success_fg, "SAVED", "已保存")
        } else {
            (p.text_muted, "STBY", "待机就绪")
        };

        let (theme_icon, theme_tip) = match theme {
            ThemeMode::Field => (ICON_MOON, "切换至 Obsidian 深色主题"),
            ThemeMode::Obsidian => (ICON_SUN, "切换至 Field 浅色主题"),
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
                                rgb(p.accent)
                            } else if has_pending {
                                rgb(OLED_SEG_AMBER)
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
                            .child(icon(theme_icon, 15.0, p.text_primary)),
                    )
                    // 刷新设备按钮
                    .child(
                        div()
                            .id("btn-refresh-devices")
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
                                el.cursor_pointer()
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

    /// 统一主操作台（保持约 86px 恒定高度，避免待机/录音/待保存切换时窗口剧烈跳动）。
    fn render_primary_deck(
        &self,
        p: Palette,
        is_recording: bool,
        pending: Option<&RecordingResult>,
        has_saved: bool,
        saved_recently: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if let Some(res) = pending {
            return self
                .render_pending_save_in_place(p, res, cx)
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
            .min_h(px(86.0))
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.record_pressed = false;
                                this.store.update(cx, |s, cx| {
                                    if s.is_recording() {
                                        s.stop_recording(cx);
                                    } else {
                                        s.start_recording(cx);
                                    }
                                });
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
                                rgb(p.accent)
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

    /// 停录后原位切换为保存确认控制台（同高度，避免主操作区下方突兀插卡跳动，且含防连点保护）。
    fn render_pending_save_in_place(
        &self,
        p: Palette,
        res: &RecordingResult,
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
                |el, t| el.opacity(t).mt(px((1.0 - t) * 4.0)),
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
                                format_hms(res.duration_secs),
                                format_size(res.file_size_bytes),
                                format_short(res.format)
                            )),
                    ),
            )
            // 底行：高辨识度「保存录音 (ENTER)」主按钮 + 低强调「不保存」按钮
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-confirm-save")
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.store.read(cx).is_pending_action_guarded() {
                                    return;
                                }
                                this.store.update(cx, |s, cx| s.confirm_save_pending(cx));
                            }))
                            .child(icon(ICON_CHECK, 15.0, 0xFAF9F6))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_ACTION))
                                    .text_color(rgb(0xFAF9F6))
                                    .child("保存录音"),
                            )
                            .child(
                                div()
                                    .ml_1()
                                    .px_1p5()
                                    .py(px(1.5))
                                    .rounded(px(3.0))
                                    .bg(rgba(0x00000028))
                                    .font(font_mono(FontWeight::SEMIBOLD))
                                    .text_size(px(10.0))
                                    .text_color(rgb(0xFAF9F6))
                                    .child("ENTER"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-discard-recording")
                            .h(px(38.0))
                            .px_3p5()
                            .rounded(px(RADIUS_SM))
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
                            .tooltip(tooltip_view(p, "放弃本次暂存录音（不写入保存目录）"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.store.read(cx).is_pending_action_guarded() {
                                    return;
                                }
                                this.store.update(cx, |s, cx| s.discard_pending(cx));
                            }))
                            .child(icon(ICON_TRASH, 14.0, p.text_secondary))
                            .child(
                                div()
                                    .font(font_ui(FontWeight::NORMAL))
                                    .text_size(px(TEXT_BODY))
                                    .text_color(rgb(p.text_secondary))
                                    .child("不保存"),
                            ),
                    ),
            )
    }

    /// 紧凑保存完成回执（展示文件名、时长大小与快捷打开/复制，无多余厚重卡片）。
    fn render_saved_receipt(
        &self,
        p: Palette,
        res: &RecordingResult,
        copied_to_clipboard: bool,
        saved_recently: bool,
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
            .flex()
            .flex_col()
            .gap_2()
            .with_animation(
                "saved-receipt-enter",
                enter_animation(DURATION_STATE_MS),
                |el, t| el.opacity(t),
            )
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
                            .child(icon(ICON_CHECK, 14.5, p.success_fg))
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

    /// 去卡片化可折叠音频路由区：默认折叠为一条清晰音源摘要行，展开后按 1px 细线行网格呈现全部设置。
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
        selected_output_id: Option<&str>,
        selected_input_id: Option<&str>,
        recordings_dir: &Path,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mic_on = include_mic && mic_available;
        let summary_tip = format!(
            "系统输出：{output_name}\n麦克风：{input_name}\n格式：{}",
            format_code(format)
        );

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
                        this.routing_expanded = !this.routing_expanded;
                        if !this.routing_expanded {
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
                                        .text_color(rgb(p.accent))
                                        .child("LOCKED"),
                                )
                            })
                            .child(icon(
                                if self.routing_expanded {
                                    ICON_CHEVRON_UP
                                } else {
                                    ICON_CHEVRON_DOWN
                                },
                                14.0,
                                p.text_secondary,
                            )),
                    ),
            )
            // 展开后的细线设置行网格（无外框嵌套卡片）
            .when(self.routing_expanded, |el| {
                el.child(
                    div()
                        .id("routing-expanded-body")
                        .mt_1()
                        .rounded(px(RADIUS_MD))
                        .bg(rgb(p.panel_bg))
                        .flex()
                        .flex_col()
                        .with_animation(
                            "routing-expand-enter",
                            enter_animation(DURATION_PANEL_MS),
                            |el, t| el.opacity(t),
                        )
                        .child(self.render_output_row(
                            p,
                            is_recording,
                            output_name,
                            outputs,
                            selected_output_id,
                            cx,
                        ))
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
                        .child(self.render_format_row(p, format, is_recording, cx))
                        .child(self.render_meeting_reminder_row(p, meeting_reminder_enabled, cx))
                        .child(render_save_dir_row(p, recordings_dir)),
                )
            })
    }

    fn render_output_row(
        &self,
        p: Palette,
        is_recording: bool,
        current_name: &str,
        outputs: &[AudioDeviceInfo],
        selected_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let can_expand = !is_recording && outputs.len() > 1;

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
        inputs: &[AudioDeviceInfo],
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
        list: &[AudioDeviceInfo],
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
            .with_animation(
                if is_output {
                    "out-picker-enter"
                } else {
                    "in-picker-enter"
                },
                enter_animation(DURATION_STATE_MS),
                |el, t| el.opacity(t),
            )
            .children(list.iter().enumerate().map(|(idx, dev)| {
                let is_selected = selected_id == Some(dev.id.as_str());
                let dev_id = dev.id.clone();
                let full_name = dev.name.clone();
                div()
                    .id(SharedString::from(format!(
                        "{}-dev-{}",
                        if is_output { "out" } else { "in" },
                        idx
                    )))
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
}

fn render_save_dir_row(p: Palette, recordings_dir: &Path) -> impl IntoElement {
    let dir_to_open = recordings_dir.to_path_buf();
    let dir_text = recordings_dir.to_string_lossy().into_owned();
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
                .gap_2()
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
                        .id("btn-open-folder")
                        .flex_none()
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
                        .tooltip(tooltip_view(p, "打开默认录音目录"))
                        .on_click(move |_, _, _| {
                            let _ = open_folder(&dir_to_open);
                        })
                        .child(icon(ICON_EXTERNAL, 12.5, p.text_primary))
                        .child(
                            div()
                                .font(font_ui(FontWeight::NORMAL))
                                .text_size(px(TEXT_LABEL))
                                .text_color(rgb(p.text_primary))
                                .child("打开"),
                        ),
                ),
        )
}

pub(crate) fn new_compact_view(
    store: Entity<RecorderStore>,
    on_expand_main: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
    cx: &mut Context<CompactRecorderView>,
) -> CompactRecorderView {
    CompactRecorderView::new(store, on_expand_main, cx)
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
}
