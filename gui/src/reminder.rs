use crate::audio::OutputFormat;
use crate::meeting::MeetingEvent;
use crate::state::{RecorderStore, UpdateState};
use crate::ui::components::{format_code, tooltip_view};
use crate::ui::fx::paint_reminder_overlay;
use crate::ui::icons::{ICON_CHECK, ICON_CLOSE, ICON_DOWNLOAD, icon};
use crate::ui::motion::{
    DURATION_REMINDER_BORDER_MS, DURATION_REMINDER_RIPPLE_MS, DURATION_REMINDER_SLIDE_MS,
    DURATION_TOAST_IN_MS, FX_FRAME_INTERVAL_MS, ease_out_cubic, enter_animation,
    recording_pulse_animation,
};
use crate::ui::tokens::{
    Palette, RADIUS_SM, TEXT_BODY, TEXT_CAPTION, TEXT_HEADING, TEXT_LABEL, font_mono, font_ui,
};
use crate::updater::ReleaseInfo;
use gpui::{
    AnimationExt as _, Context, Entity, FontWeight, Render, Subscription, Task, Window, canvas,
    div, prelude::*, px, rgb, rgba,
};
use std::rc::Rc;
use std::time::{Duration, Instant};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const REMINDER_WIDTH: f32 = 376.0;
pub const REMINDER_HEIGHT: f32 = 136.0;
pub const REMINDER_SCREEN_MARGIN: f32 = 16.0;

const AUTO_DISMISS_DURATION: Duration = Duration::from_secs(20);
const STARTED_FEEDBACK_DURATION: Duration = Duration::from_millis(1_300);
const ERROR_DURATION: Duration = Duration::from_secs(5);
const PROMPT_TICK_MS: u64 = 50;
const FAST_TICK_MS: u64 = 33;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CardPhase {
    Prompt,
    StartedFeedback,
    Error(String),
}

/// 会议开始右下角浮窗提醒卡片（TE 工业风，置顶但不抢占会议窗口焦点）。
pub struct ReminderCardView {
    store: Entity<RecorderStore>,
    meeting: MeetingEvent,
    phase: CardPhase,
    hovered: bool,
    remaining: Duration,
    total: Duration,
    entered_at: Instant,
    ripple_started_at: Option<Instant>,
    last_tick: Instant,
    _store_sub: Subscription,
    _timer_task: Option<Task<()>>,
}

impl ReminderCardView {
    pub fn new(
        store: Entity<RecorderStore>,
        meeting: MeetingEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.observe(&store, |_, _, cx| {
            cx.notify();
        });
        let reduce_motion_init = cx.reduce_motion();
        let initial_tick_ms = if reduce_motion_init {
            PROMPT_TICK_MS
        } else {
            FX_FRAME_INTERVAL_MS
        };
        let timer_task = cx.spawn_in(window, async move |this, cx| {
            let mut next_tick_ms = initial_tick_ms;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(next_tick_ms))
                    .await;
                let step = this.update_in(cx, |view, window, cx| {
                    // 若用户已从主界面/托盘开始录制或关闭了会议提醒，自动收起未点击的提示卡片
                    if view.phase == CardPhase::Prompt
                        && view.store.read(cx).should_suppress_meeting_reminder()
                    {
                        window.remove_window();
                        return None;
                    }

                    let now = Instant::now();
                    let elapsed = now.saturating_duration_since(view.last_tick);
                    view.last_tick = now;

                    let reduce_motion = cx.reduce_motion();
                    let m10_active = !reduce_motion
                        && (now.saturating_duration_since(view.entered_at)
                            < Duration::from_millis(DURATION_REMINDER_BORDER_MS + 30)
                            || view.ripple_started_at.is_some_and(|at| {
                                now.saturating_duration_since(at)
                                    < Duration::from_millis(DURATION_REMINDER_RIPPLE_MS + 30)
                            }));

                    if view.phase == CardPhase::Prompt && view.hovered {
                        if m10_active {
                            cx.notify();
                            return Some(FX_FRAME_INTERVAL_MS);
                        }
                        return Some(PROMPT_TICK_MS);
                    }
                    if view.remaining <= elapsed {
                        view.remaining = Duration::ZERO;
                        window.remove_window();
                        return None;
                    }
                    view.remaining -= elapsed;
                    cx.notify();
                    if m10_active {
                        Some(FX_FRAME_INTERVAL_MS)
                    } else {
                        Some(match view.phase {
                            CardPhase::Prompt => PROMPT_TICK_MS,
                            CardPhase::StartedFeedback | CardPhase::Error(_) => FAST_TICK_MS,
                        })
                    }
                });
                match step {
                    Ok(Some(ms)) => next_tick_ms = ms,
                    _ => break,
                }
            }
        });

        let now = Instant::now();
        Self {
            store,
            meeting,
            phase: CardPhase::Prompt,
            hovered: false,
            remaining: AUTO_DISMISS_DURATION,
            total: AUTO_DISMISS_DURATION,
            entered_at: now,
            ripple_started_at: None,
            last_tick: now,
            _store_sub: store_sub,
            _timer_task: Some(timer_task),
        }
    }

    fn on_start_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 若点击瞬间外部已启动录音，直接收起卡片而不误报启动失败
        if self.store.read(cx).is_recording() {
            self.on_dismiss_clicked(window);
            return;
        }
        let tag = self.meeting.file_tag.to_string();
        let started = self
            .store
            .update(cx, |store, cx| store.start_recording_with_tag(Some(tag), cx));
        let now = Instant::now();
        self.last_tick = now;
        if started {
            // 短暂展示「已开始录制」反馈后自动收起，进入后台静默录制（托盘图标已切为红点录制态）
            self.phase = CardPhase::StartedFeedback;
            self.hovered = false;
            self.remaining = STARTED_FEEDBACK_DURATION;
            self.total = STARTED_FEEDBACK_DURATION;
            if !cx.reduce_motion() {
                self.ripple_started_at = Some(now);
            }
        } else {
            let err = self
                .store
                .read(cx)
                .error_message
                .clone()
                .unwrap_or_else(|| "当前无法启动录音，请打开主界面检查音频设备。".to_string());
            self.phase = CardPhase::Error(err);
            self.remaining = ERROR_DURATION;
            self.total = ERROR_DURATION;
        }
        cx.notify();
    }

    fn on_dismiss_clicked(&mut self, window: &mut Window) {
        self._timer_task = None;
        window.remove_window();
    }
}

impl Render for ReminderCardView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, format, mic_active) = {
            let s = self.store.read(cx);
            (s.theme, s.format, s.include_mic && !s.devices.inputs.is_empty())
        };
        let p = Palette::for_theme(theme);

        let progress_ratio = if self.total.is_zero() {
            0.0
        } else {
            (self.remaining.as_secs_f32() / self.total.as_secs_f32()).clamp(0.0, 1.0)
        };
        let countdown_paused = self.phase == CardPhase::Prompt && self.hovered;

        let reduce_motion = cx.reduce_motion();
        let now = Instant::now();
        let enter_elapsed = now.saturating_duration_since(self.entered_at).as_secs_f32();
        let (slide_x, enter_opacity) = if reduce_motion {
            (0.0_f32, 1.0_f32)
        } else {
            let slide_t = (enter_elapsed / (DURATION_REMINDER_SLIDE_MS as f32 / 1000.0)).clamp(0.0, 1.0);
            let eased = ease_out_cubic(slide_t);
            ((1.0 - eased) * 24.0, eased)
        };
        let border_orbit_t = if reduce_motion {
            None
        } else {
            let dur = DURATION_REMINDER_BORDER_MS as f32 / 1000.0;
            if enter_elapsed < dur {
                Some((enter_elapsed / dur).clamp(0.0, 1.0))
            } else {
                None
            }
        };
        let ripple_t = if reduce_motion {
            None
        } else {
            self.ripple_started_at.and_then(|at| {
                let s = now.saturating_duration_since(at).as_secs_f32();
                let dur = DURATION_REMINDER_RIPPLE_MS as f32 / 1000.0;
                if s < dur {
                    Some((s / dur).clamp(0.0, 1.0))
                } else {
                    None
                }
            })
        };

        // 末尾 180ms 自然淡出（减少动态效果模式下直接保持不透明直至关闭）
        let fade_out_opacity = if !reduce_motion && self.remaining < Duration::from_millis(180) {
            (self.remaining.as_secs_f32() / 0.18).clamp(0.0, 1.0)
        } else {
            1.0
        };

        div()
            .size_full()
            .overflow_hidden()
            .bg(rgb(p.chassis_bg))
            .child(
                div()
                    .id("meeting-reminder-card")
                    .relative()
                    .size_full()
                    .left(px(slide_x))
                    .bg(rgb(p.chassis_bg))
                    .text_color(rgb(p.text_primary))
                    .font(font_ui(FontWeight::NORMAL))
                    .border_1()
                    .border_color(if self.phase == CardPhase::StartedFeedback {
                        rgba(p.accent_border)
                    } else {
                        rgb(p.grid_line).into()
                    })
                    .opacity(enter_opacity * fade_out_opacity)
                    .flex()
                    .flex_col()
                    .justify_between()
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.hovered = *hovered;
                        this.last_tick = Instant::now();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .px_4()
                            .pt_3()
                            .pb_3()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .child(self.render_top_group(p, format, mic_active, cx))
                            .child(self.render_actions(p, cx)),
                    )
                    // 底部 2.5px 自动收起倒计时进度条（悬停暂停时弱化提示）
                    .child(
                        div()
                            .w_full()
                            .h(px(2.5))
                            .bg(rgb(p.panel_bg))
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(progress_ratio))
                                    .bg(if countdown_paused {
                                        rgb(p.text_muted)
                                    } else {
                                        rgb(p.accent)
                                    }),
                            ),
                    )
                    // M10 非交互效果叠加画布：橘红边框走光一圈后停住 + 点击开始录制冲击环
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                paint_reminder_overlay(
                                    bounds,
                                    border_orbit_t,
                                    ripple_t,
                                    reduce_motion,
                                    window,
                                );
                            },
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
    }
}

fn format_meeting_title(app_name: &str) -> String {
    if app_name.ends_with("会议") {
        format!("检测到 {app_name} 已开始")
    } else {
        format!("检测到 {app_name} 会议已开始")
    }
}

impl ReminderCardView {
    fn render_top_group(
        &self,
        p: Palette,
        format: OutputFormat,
        mic_active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (code, title) = match &self.phase {
            CardPhase::Prompt => ("MEETING", format_meeting_title(self.meeting.app_name)),
            CardPhase::StartedFeedback => ("REC", "已开始后台录制".to_string()),
            CardPhase::Error(_) => ("ALERT", "启动录制失败".to_string()),
        };

        let status_dot = div()
            .flex_none()
            .w(px(7.5))
            .h(px(7.5))
            .rounded_full()
            .bg(rgb(p.accent));
        let status_dot = if self.phase == CardPhase::StartedFeedback {
            status_dot
                .with_animation(
                    "reminder-rec-pulse",
                    recording_pulse_animation(),
                    |el, alpha| el.opacity(alpha),
                )
                .into_any_element()
        } else {
            status_dot.into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap_1p5()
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
                            .gap_2()
                            .child(status_dot)
                            .child(
                                div()
                                    .flex_none()
                                    .font(font_mono(FontWeight::BOLD))
                                    .text_size(px(TEXT_CAPTION))
                                    .text_color(rgb(p.accent_text))
                                    .child(code),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .font(font_ui(FontWeight::SEMIBOLD))
                                    .text_size(px(TEXT_HEADING))
                                    .text_color(rgb(p.text_primary))
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-reminder-close")
                            .flex_none()
                            .w(px(26.0))
                            .h(px(26.0))
                            .rounded(px(RADIUS_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .tooltip(tooltip_view(p, "关闭提醒"))
                            .on_click(cx.listener(|this, _, window, _| {
                                this.on_dismiss_clicked(window);
                            }))
                            .child(icon(ICON_CLOSE, 14.0, p.text_secondary)),
                    ),
            )
            .when(self.phase == CardPhase::Prompt, |el| {
                el.child(
                    div()
                        .pl(px(15.5))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .font(font_mono(FontWeight::MEDIUM))
                                .text_size(px(TEXT_CAPTION))
                                .text_color(rgb(p.text_secondary))
                                .child(format_code(format)),
                        )
                        .child(
                            div()
                                .text_size(px(TEXT_CAPTION))
                                .text_color(rgb(p.text_muted))
                                .child("·"),
                        )
                        .child(
                            div()
                                .font(font_ui(FontWeight::NORMAL))
                                .text_size(px(TEXT_LABEL))
                                .text_color(rgb(p.text_secondary))
                                .child(if mic_active {
                                    "系统声音 + 麦克风"
                                } else {
                                    "仅系统声音"
                                }),
                        ),
                )
            })
    }

    fn render_actions(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.phase {
            CardPhase::Prompt => div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("btn-reminder-start")
                        .flex_1()
                        .h(px(36.0))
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
                        .on_click(cx.listener(|this, _, window, cx| this.on_start_clicked(window, cx)))
                        .child(
                            div()
                                .w(px(8.0))
                                .h(px(8.0))
                                .rounded_full()
                                .bg(rgb(p.on_accent_fg)),
                        )
                        .child(
                            div()
                                .font(font_ui(FontWeight::SEMIBOLD))
                                .text_size(px(TEXT_BODY))
                                .text_color(rgb(p.on_accent_fg))
                                .child("一键开始录制"),
                        ),
                )
                .child(
                    div()
                        .id("btn-reminder-ignore")
                        .h(px(36.0))
                        .px_3p5()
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
                        .on_click(cx.listener(|this, _, window, _| {
                            this.on_dismiss_clicked(window);
                        }))
                        .child(
                            div()
                                .font(font_ui(FontWeight::NORMAL))
                                .text_size(px(TEXT_LABEL))
                                .text_color(rgb(p.text_secondary))
                                .child("本次忽略"),
                        ),
                )
                .into_any_element(),
            CardPhase::StartedFeedback => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(icon(ICON_CHECK, 14.5, p.accent))
                        .child(
                            div()
                                .font(font_ui(FontWeight::MEDIUM))
                                .text_size(px(TEXT_BODY))
                                .text_color(rgb(p.text_primary))
                                .child(format!("正在后台录制 {} 音频", self.meeting.app_name)),
                        ),
                )
                .child(
                    div()
                        .font(font_ui(FontWeight::NORMAL))
                        .text_size(px(TEXT_LABEL))
                        .text_color(rgb(p.text_secondary))
                        .child("托盘图标已切换为红点态，点击托盘可随时查看或停止"),
                )
                .into_any_element(),
            CardPhase::Error(msg) => div()
                .font(font_ui(FontWeight::NORMAL))
                .text_size(px(TEXT_BODY))
                .text_color(rgb(p.err_fg))
                .child(msg.clone())
                .into_any_element(),
        }
    }
}

/// 后台托盘驻留时的新版本右下角浮窗提醒卡片（TE 工业风，置顶不抢焦点，支持一键更新或跳过此版本）。
pub struct UpdateCardView {
    store: Entity<RecorderStore>,
    release: ReleaseInfo,
    on_start_update: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
    hovered: bool,
    remaining: Duration,
    total: Duration,
    last_tick: Instant,
    _store_sub: Subscription,
    _timer_task: Option<Task<()>>,
}

impl UpdateCardView {
    pub fn new(
        store: Entity<RecorderStore>,
        release: ReleaseInfo,
        on_start_update: Rc<dyn Fn(&mut Window, &mut gpui::App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.observe(&store, |_, _, cx| {
            cx.notify();
        });
        let timer_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(PROMPT_TICK_MS))
                    .await;
                let keep_going = this
                    .update_in(cx, |view, window, cx| {
                        let should_close = {
                            let s = view.store.read(cx);
                            s.is_recording()
                                || s.has_pending()
                                || !matches!(s.update_state, UpdateState::Available(_))
                        };
                        if should_close {
                            window.remove_window();
                            return false;
                        }

                        let now = Instant::now();
                        let elapsed = now.saturating_duration_since(view.last_tick);
                        view.last_tick = now;

                        if view.hovered {
                            return true;
                        }
                        if view.remaining <= elapsed {
                            view.remaining = Duration::ZERO;
                            window.remove_window();
                            return false;
                        }
                        view.remaining -= elapsed;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });

        Self {
            store,
            release,
            on_start_update,
            hovered: false,
            remaining: AUTO_DISMISS_DURATION,
            total: AUTO_DISMISS_DURATION,
            last_tick: Instant::now(),
            _store_sub: store_sub,
            _timer_task: Some(timer_task),
        }
    }

    fn on_dismiss_clicked(&mut self, window: &mut Window) {
        self._timer_task = None;
        window.remove_window();
    }
}

impl Render for UpdateCardView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.store.read(cx).theme;
        let p = Palette::for_theme(theme);

        let progress_ratio = if self.total.is_zero() {
            0.0
        } else {
            (self.remaining.as_secs_f32() / self.total.as_secs_f32()).clamp(0.0, 1.0)
        };
        let fade_out_opacity = if !cx.reduce_motion() && self.remaining < Duration::from_millis(180)
        {
            (self.remaining.as_secs_f32() / 0.18).clamp(0.0, 1.0)
        } else {
            1.0
        };

        let subtitle = self
            .release
            .summary
            .clone()
            .unwrap_or_else(|| format!("v{APP_VERSION} → v{} · 点击即可自动校验并替换", self.release.version));
        let on_start_update = Rc::clone(&self.on_start_update);
        let skip_ver = self.release.version.clone();

        div()
            .id("update-reminder-card")
            .size_full()
            .bg(rgb(p.chassis_bg))
            .text_color(rgb(p.text_primary))
            .font(font_ui(FontWeight::NORMAL))
            .border_1()
            .border_color(rgba(p.accent_border))
            .opacity(fade_out_opacity)
            .flex()
            .flex_col()
            .justify_between()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                this.last_tick = Instant::now();
                cx.notify();
            }))
            .with_animation(
                "update-card-enter",
                enter_animation(DURATION_TOAST_IN_MS),
                |el, t| el.opacity(t).pt(px((1.0 - t) * 6.0)),
            )
            .child(
                div()
                    .flex_1()
                    .px_4()
                    .pt_3()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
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
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .w(px(7.5))
                                                    .h(px(7.5))
                                                    .rounded_full()
                                                    .bg(rgb(p.accent)),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .font(font_mono(FontWeight::BOLD))
                                                    .text_size(px(TEXT_CAPTION))
                                                    .text_color(rgb(p.accent_text))
                                                    .child("UPDATE"),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .truncate()
                                                    .font(font_ui(FontWeight::SEMIBOLD))
                                                    .text_size(px(TEXT_HEADING))
                                                    .text_color(rgb(p.text_primary))
                                                    .child(format!(
                                                        "发现新版本 v{}",
                                                        self.release.version
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("btn-update-card-close")
                                            .flex_none()
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded(px(RADIUS_SM))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                                            .active(move |s| s.bg(rgb(p.well_bg)))
                                            .tooltip(tooltip_view(p, "稍后提醒"))
                                            .on_click(cx.listener(|this, _, window, _| {
                                                this.on_dismiss_clicked(window);
                                            }))
                                            .child(icon(ICON_CLOSE, 14.0, p.text_secondary)),
                                    ),
                            )
                            .child(
                                div()
                                    .pl(px(15.5))
                                    .overflow_hidden()
                                    .truncate()
                                    .font(font_ui(FontWeight::NORMAL))
                                    .text_size(px(TEXT_LABEL))
                                    .text_color(rgb(p.text_secondary))
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("btn-update-card-now")
                                    .flex_1()
                                    .h(px(36.0))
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
                                    .on_click(move |_, window, cx| {
                                        on_start_update(window, cx);
                                    })
                                    .child(icon(ICON_DOWNLOAD, 14.0, p.on_accent_fg))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::SEMIBOLD))
                                            .text_size(px(TEXT_BODY))
                                            .text_color(rgb(p.on_accent_fg))
                                            .child("一键更新"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-update-card-skip")
                                    .h(px(36.0))
                                    .px_3()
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
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let ver = skip_ver.clone();
                                        this.store.update(cx, |s, cx| {
                                            s.ignore_update_version(ver, cx);
                                        });
                                        this.on_dismiss_clicked(window);
                                    }))
                                    .child(
                                        div()
                                            .font(font_ui(FontWeight::NORMAL))
                                            .text_size(px(TEXT_LABEL))
                                            .text_color(rgb(p.text_secondary))
                                            .child("跳过此版本"),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(2.5))
                    .bg(rgb(p.panel_bg))
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(progress_ratio))
                            .bg(if self.hovered {
                                rgb(p.text_muted)
                            } else {
                                rgb(p.accent)
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_meeting_title_no_duplicate_word() {
        assert_eq!(format_meeting_title("腾讯会议"), "检测到 腾讯会议 已开始");
        assert_eq!(format_meeting_title("飞书会议"), "检测到 飞书会议 已开始");
        assert_eq!(format_meeting_title("Zoom"), "检测到 Zoom 会议已开始");
        assert_eq!(
            format_meeting_title("Microsoft Teams"),
            "检测到 Microsoft Teams 会议已开始"
        );
    }
}
