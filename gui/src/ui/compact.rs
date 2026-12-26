use crate::platform::{format_hms_parts, set_window_under_cursor_topmost};
use crate::state::RecorderStore;
use crate::ui::components::tooltip_view;
use crate::ui::display::render_rolling_timecode;
use crate::ui::fx::{DigitRoller, paint_compact_bottom_ribbon};
use crate::ui::icons::{ICON_ALERT, ICON_EXPAND, ICON_PIN, ICON_PIN_OFF, icon};
use crate::ui::motion::{
    DURATION_COMPACT_FLASH_MS, FX_FRAME_INTERVAL_MS, MeterBallistics, recording_pulse_animation,
};
use crate::ui::tokens::{
    OLED_ACCENT, OLED_HAIRLINE, OLED_SEG_AMBER, OLED_SEG_NOMINAL, OLED_SEG_OFF, OLED_SEG_SUCCESS,
    OLED_TEXT_BRIGHT, OLED_TEXT_COLON, OLED_TEXT_COLON_STANDBY, OLED_TEXT_MUTED, OLED_TEXT_STANDBY,
    Palette, RADIUS_SM, TEXT_TIMECODE_COMPACT, font_mono,
};
use crate::ui::{RecorderUiPhase, recorder_ui_phase};
use gpui::{
    AnimationExt as _, Context, Entity, FontWeight, Render, Role, Subscription, Task, Window,
    WindowControlArea, canvas, div, prelude::*, px, rgb, rgba,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const COMPACT_WINDOW_WIDTH: f32 = 344.0;
pub const COMPACT_WINDOW_HEIGHT: f32 = 76.0;
pub const COMPACT_SCREEN_MARGIN: f32 = 20.0;

const COMPACT_METER_SEGMENTS: usize = 10;

/// 迷你录音控制条（共享主 RecorderStore，支持拖动记忆位置、异常指示、置顶切换、不抢焦点、无缝恢复主窗口）。
pub struct CompactRecorderView {
    store: Entity<RecorderStore>,
    on_expand_main: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
    sys_meter: MeterBallistics,
    mic_meter: MeterBallistics,
    digit_roller: DigitRoller,
    last_phase: RecorderUiPhase,
    last_save_seq: u64,
    bottom_flash: Option<(u32, Instant)>,
    window_visible: Rc<Cell<bool>>,
    last_meter_tick: Option<Instant>,
    last_render_at: Option<Instant>,
    _fx_task: Option<Task<()>>,
    _bounds_sub: Subscription,
    _save_pos_task: Option<Task<()>>,
    _store_sub: Subscription,
}

impl CompactRecorderView {
    pub fn new(
        store: Entity<RecorderStore>,
        on_expand_main: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (initial_phase, initial_save_seq, initial_elapsed) = {
            let s = store.read(cx);
            (
                recorder_ui_phase(s.is_recording(), s.has_pending()),
                s.save_seq,
                s.current_elapsed_secs(),
            )
        };
        let mut digit_roller = DigitRoller::default();
        let (hh, mm, ss) = format_hms_parts(initial_elapsed);
        digit_roller.update(&hh, &mm, &ss, Instant::now(), true);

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
            let (next_phase, cur_save_seq) = {
                let s = store.read(cx);
                (
                    recorder_ui_phase(s.is_recording(), s.has_pending()),
                    s.save_seq,
                )
            };
            let prev_phase = this.last_phase;
            this.last_phase = next_phase;

            // M9 状态切换底边颜色闪过：开始橘红 / 停录琥珀 / 保存绿
            if !reduce_motion {
                if next_phase == RecorderUiPhase::Recording
                    && prev_phase != RecorderUiPhase::Recording
                {
                    this.bottom_flash = Some((OLED_ACCENT, now));
                } else if prev_phase == RecorderUiPhase::Recording
                    && next_phase == RecorderUiPhase::PendingSave
                {
                    this.bottom_flash = Some((OLED_SEG_AMBER, now));
                }
                if cur_save_seq != this.last_save_seq {
                    this.bottom_flash = Some((OLED_SEG_SUCCESS, now));
                }
            }
            this.last_save_seq = cur_save_seq;
            cx.notify();
        });
        let bounds_sub = cx.observe_window_bounds(window, |this, window, cx| {
            let origin = window.window_bounds().get_bounds().origin;
            let pos = (
                f32::from(origin.x).round() as i32,
                f32::from(origin.y).round() as i32,
            );
            this.store.update(cx, |s, _| s.set_compact_pos(pos, false));
            // 拖动过程中防抖落盘，松手后 280ms 写入 settings.ini
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(280))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.store.read(cx).persist_compact_pos_now();
                    view._save_pos_task = None;
                });
            });
            this._save_pos_task = Some(task);
        });
        Self {
            store,
            on_expand_main,
            sys_meter: MeterBallistics::default(),
            mic_meter: MeterBallistics::default(),
            digit_roller,
            last_phase: initial_phase,
            last_save_seq: initial_save_seq,
            bottom_flash: None,
            window_visible,
            last_meter_tick: None,
            last_render_at: None,
            _fx_task: None,
            _bounds_sub: bounds_sub,
            _save_pos_task: None,
            _store_sub: store_sub,
        }
    }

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
                        let is_rec = view.store.read(cx).is_recording();

                        let flash_active = view.bottom_flash.is_some_and(|(_, started)| {
                            now.saturating_duration_since(started)
                                < Duration::from_millis(DURATION_COMPACT_FLASH_MS)
                        });
                        if !flash_active {
                            view.bottom_flash = None;
                        }
                        view.digit_roller.prune_expired(now);
                        let digits_active = view.digit_roller.is_active(now);

                        let still_needed = !reduce_motion
                            && (is_rec || flash_active || digits_active);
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
}

impl Render for CompactRecorderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            theme,
            is_recording,
            has_pending,
            mic_active,
            always_on_top,
            elapsed,
            sys_lvl,
            mic_lvl,
            alert_summary,
        ) = {
            let s = self.store.read(cx);
            let (sys_lvl, mic_lvl, mut alerts) = if let Some(active) = s.active.as_ref() {
                (
                    active.metrics.sys_level(),
                    active.metrics.mic_level(),
                    active.metrics.warnings_snapshot(),
                )
            } else {
                (0.0, 0.0, Vec::new())
            };
            if let Some(pending) = s.pending_save.as_ref() {
                for w in &pending.warnings {
                    if !alerts.contains(w) {
                        alerts.push(w.clone());
                    }
                }
            }
            if let Some(err) = s.error_message.as_ref()
                && !alerts.contains(err)
            {
                alerts.push(err.clone());
            }
            if let Some(dir_err) = s.save_dir_error.as_ref() {
                let msg = format!(
                    "保存目录不可用：{}（{}）",
                    dir_err.failed_dir.display(),
                    dir_err.detail
                );
                if !alerts.contains(&msg) {
                    alerts.push(msg);
                }
            }
            if s.devices.outputs.is_empty() {
                let msg = "未检测到可用的系统音频输出设备".to_string();
                if !alerts.contains(&msg) {
                    alerts.push(msg);
                }
            }
            let summary = if alerts.is_empty() {
                None
            } else {
                Some(format!("{}\n（点击打开主窗口查看详情）", alerts.join("\n")))
            };
            (
                s.theme,
                s.is_recording(),
                s.has_pending(),
                s.include_mic && !s.devices.inputs.is_empty(),
                s.compact_always_on_top,
                s.current_elapsed_secs(),
                sys_lvl,
                mic_lvl,
                summary,
            )
        };

        let reduce_motion = cx.reduce_motion();
        let now = Instant::now();
        let dt = self
            .last_meter_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
            .unwrap_or(0.033)
            .clamp(0.0, 0.1);
        self.last_meter_tick = Some(now);
        self.last_render_at = Some(now);
        if is_recording {
            self.sys_meter.update(sys_lvl, dt);
            if mic_active {
                self.mic_meter.update(mic_lvl, dt);
            } else {
                self.mic_meter.reset();
            }
        } else {
            self.sys_meter.reset();
            self.mic_meter.reset();
        }

        let (hh, mm, ss) = format_hms_parts(elapsed);
        self.digit_roller.update(&hh, &mm, &ss, now, reduce_motion);
        let timecode_snap = self.digit_roller.snapshot(now);

        let flash_state = self.bottom_flash.and_then(|(color_hex, started)| {
            let secs = now.saturating_duration_since(started).as_secs_f32();
            let dur = DURATION_COMPACT_FLASH_MS as f32 / 1000.0;
            if secs < dur {
                Some((color_hex, (secs / dur).clamp(0.0, 1.0)))
            } else {
                None
            }
        });
        if flash_state.is_none() {
            self.bottom_flash = None;
        }

        let visible_now = window.visibility().is_visible();
        self.window_visible.set(visible_now);
        let need_fx = visible_now
            && !reduce_motion
            && (is_recording || flash_state.is_some() || self.digit_roller.is_active(now));
        if need_fx {
            self.ensure_fx_task(window, cx);
        }

        let ribbon_level = self
            .sys_meter
            .display
            .max(if mic_active { self.mic_meter.display } else { 0.0 });
        let p = Palette::for_theme(theme);
        let on_expand = Rc::clone(&self.on_expand_main);
        let on_expand_after_stop = Rc::clone(&self.on_expand_main);
        let on_expand_from_alert = Rc::clone(&self.on_expand_main);

        let status_dot = div()
            .flex_none()
            .w(px(7.5))
            .h(px(7.5))
            .rounded_full()
            .bg(if is_recording {
                rgb(OLED_ACCENT)
            } else if has_pending {
                rgb(OLED_SEG_AMBER)
            } else {
                rgb(OLED_SEG_OFF)
            });
        let status_dot = if is_recording {
            status_dot
                .with_animation(
                    "compact-rec-pulse",
                    recording_pulse_animation(),
                    |el, alpha| el.opacity(alpha),
                )
                .into_any_element()
        } else {
            status_dot.into_any_element()
        };

        div()
            .id("compact-recorder-root")
            .relative()
            .size_full()
            .px_3()
            .py_2()
            .bg(rgb(p.oled_bg))
            .border_1()
            .border_color(if is_recording {
                rgba(p.accent_border)
            } else {
                rgb(p.oled_border).into()
            })
            .flex()
            .items_center()
            .justify_between()
            .gap_2p5()
            // 左侧可拖拽区域：状态灯 + 时间码 + 双路微型电平条
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(status_dot)
                                    .child(
                                        div()
                                            .font(font_mono(FontWeight::BOLD))
                                            .text_size(px(10.0))
                                            .text_color(if is_recording {
                                                rgb(OLED_ACCENT)
                                            } else if has_pending {
                                                rgb(OLED_SEG_AMBER)
                                            } else {
                                                rgb(OLED_TEXT_MUTED)
                                            })
                                            .child(if is_recording {
                                                "REC"
                                            } else if has_pending {
                                                "HOLD"
                                            } else {
                                                "STBY"
                                            }),
                                    ),
                            )
                            .child(render_rolling_timecode(
                                timecode_snap,
                                TEXT_TIMECODE_COMPACT,
                                23.0,
                                if is_recording {
                                    OLED_TEXT_BRIGHT
                                } else {
                                    OLED_TEXT_STANDBY
                                },
                                if is_recording {
                                    OLED_TEXT_COLON
                                } else {
                                    OLED_TEXT_COLON_STANDBY
                                },
                                0.0,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(72.0))
                            .pl_2()
                            .border_l_1()
                            .border_color(rgb(OLED_HAIRLINE))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap_1p5()
                            .child(render_compact_meter("SYS", self.sys_meter, is_recording))
                            .child(render_compact_meter(
                                "MIC",
                                self.mic_meter,
                                is_recording && mic_active,
                            )),
                    ),
            )
            // 右侧操作区：异常琥珀提示 + 主录/停按钮 + 置顶切换 + 恢复完整窗口
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when_some(alert_summary, |el, msg| {
                        el.child(
                            div()
                                .id("btn-compact-alert")
                                .role(Role::Button)
                                .aria_label("录音状态异常，点击打开主窗口查看")
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(RADIUS_SM))
                                .bg(rgba(0xF59E0B24))
                                .border_1()
                                .border_color(rgba(0xF59E0B88))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(0xF59E0B3D)))
                                .tooltip(tooltip_view(p, msg))
                                .on_click(move |_, window, cx| {
                                    on_expand_from_alert(window, cx);
                                })
                                .child(icon(ICON_ALERT, 14.0, OLED_SEG_AMBER)),
                        )
                    })
                    .child(
                        div()
                            .id("btn-compact-record-toggle")
                            .w(px(34.0))
                            .h(px(34.0))
                            .rounded_full()
                            .bg(if has_pending {
                                rgb(OLED_SEG_AMBER)
                            } else {
                                rgb(p.accent)
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(if has_pending {
                                    rgb(0xD98A09)
                                } else {
                                    rgb(p.accent_hover)
                                })
                            })
                            .active(move |s| s.bg(rgb(p.accent_active)))
                            .tooltip(tooltip_view(
                                p,
                                if is_recording {
                                    "停止录音并打开保存确认"
                                } else if has_pending {
                                    "打开主窗口确认保存"
                                } else {
                                    "开始录音"
                                },
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let (rec, pending) = {
                                    let s = this.store.read(cx);
                                    (s.is_recording(), s.has_pending())
                                };
                                if rec {
                                    this.store.update(cx, |s, cx| s.stop_recording(cx));
                                    on_expand_after_stop(window, cx);
                                } else if pending {
                                    on_expand_after_stop(window, cx);
                                } else {
                                    let ok = this.store.update(cx, |s, cx| s.start_recording(cx));
                                    if !ok {
                                        on_expand_after_stop(window, cx);
                                    }
                                }
                            }))
                            .child(if is_recording {
                                div()
                                    .w(px(11.0))
                                    .h(px(11.0))
                                    .rounded(px(2.5))
                                    .bg(rgb(0xFAF9F6))
                            } else {
                                div()
                                    .w(px(11.0))
                                    .h(px(11.0))
                                    .rounded_full()
                                    .bg(rgb(0xFAF9F6))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .id("btn-compact-pin")
                                    .w(px(26.0))
                                    .h(px(24.0))
                                    .rounded(px(RADIUS_SM))
                                    .bg(if always_on_top {
                                        rgba(p.accent_tint)
                                    } else {
                                        rgb(0x1B1D24).into()
                                    })
                                    .border_1()
                                    .border_color(if always_on_top {
                                        rgba(p.accent_border)
                                    } else {
                                        rgb(OLED_HAIRLINE).into()
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(0x272A34)))
                                    .tooltip(tooltip_view(
                                        p,
                                        if always_on_top {
                                            "取消窗口置顶"
                                        } else {
                                            "窗口置顶"
                                        },
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let next = !this.store.read(cx).compact_always_on_top;
                                        if set_window_under_cursor_topmost(next) {
                                            this.store.update(cx, |s, cx| {
                                                s.set_compact_always_on_top(next, cx);
                                            });
                                        }
                                    }))
                                    .child(icon(
                                        if always_on_top { ICON_PIN } else { ICON_PIN_OFF },
                                        13.0,
                                        if always_on_top {
                                            OLED_ACCENT
                                        } else {
                                            OLED_TEXT_MUTED
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .id("btn-compact-expand")
                                    .w(px(26.0))
                                    .h(px(24.0))
                                    .rounded(px(RADIUS_SM))
                                    .bg(rgb(0x1B1D24))
                                    .border_1()
                                    .border_color(rgb(OLED_HAIRLINE))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(0x272A34)))
                                    .tooltip(tooltip_view(p, "恢复完整主窗口"))
                                    .on_click(move |_, window, cx| {
                                        on_expand(window, cx);
                                    })
                                    .child(icon(ICON_EXPAND, 13.0, OLED_TEXT_STANDBY)),
                            ),
                    ),
            )
            // M9 底边 2px 声控光带 + 开始/停录/保存状态颜色闪过（非交互效果层）
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        paint_compact_bottom_ribbon(
                            bounds,
                            is_recording,
                            ribbon_level,
                            flash_state,
                            reduce_motion,
                            window,
                        );
                    },
                )
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(2.0)),
            )
    }
}

fn render_compact_meter(tag: &'static str, meter: MeterBallistics, active: bool) -> impl IntoElement {
    let clamped = meter.display.clamp(0.0, 1.0);
    let lit = if active && clamped > 0.01 {
        ((clamped * COMPACT_METER_SEGMENTS as f32).ceil() as usize).clamp(1, COMPACT_METER_SEGMENTS)
    } else {
        0
    };
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .w(px(24.0))
                .flex_none()
                .font(font_mono(FontWeight::SEMIBOLD))
                .text_size(px(9.5))
                .text_color(if active {
                    rgb(OLED_TEXT_STANDBY)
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
                .gap(px(1.5))
                .children((0..COMPACT_METER_SEGMENTS).map(|idx| {
                    let ratio = (idx + 1) as f32 / COMPACT_METER_SEGMENTS as f32;
                    let color = if idx >= lit {
                        OLED_SEG_OFF
                    } else if ratio > 0.90 {
                        OLED_ACCENT
                    } else if ratio > 0.75 {
                        OLED_SEG_AMBER
                    } else {
                        OLED_SEG_NOMINAL
                    };
                    div()
                        .flex_1()
                        .h(px(5.0))
                        .rounded(px(1.0))
                        .bg(rgb(color))
                })),
        )
}
