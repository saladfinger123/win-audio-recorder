use crate::audio::OutputFormat;
use crate::meeting::MeetingEvent;
use crate::state::RecorderStore;
use crate::ui::{
    FONT_MONO, FONT_UI, ICON_CHECK, ICON_CLOSE, Palette, format_code, icon, tnum,
};
use gpui::{
    Animation, AnimationExt as _, Context, Entity, FontWeight, Render, Subscription, Task, Window,
    div, prelude::*, pulsating_between, px, rgb, rgba,
};
use std::time::{Duration, Instant};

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
        let timer_task = cx.spawn_in(window, async move |this, cx| {
            let mut next_tick_ms = PROMPT_TICK_MS;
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

                    if view.phase == CardPhase::Prompt && view.hovered {
                        return Some(PROMPT_TICK_MS);
                    }
                    if view.remaining <= elapsed {
                        view.remaining = Duration::ZERO;
                        window.remove_window();
                        return None;
                    }
                    view.remaining -= elapsed;
                    cx.notify();
                    Some(match view.phase {
                        CardPhase::Prompt => PROMPT_TICK_MS,
                        CardPhase::StartedFeedback | CardPhase::Error(_) => FAST_TICK_MS,
                    })
                });
                match step {
                    Ok(Some(ms)) => next_tick_ms = ms,
                    _ => break,
                }
            }
        });

        Self {
            store,
            meeting,
            phase: CardPhase::Prompt,
            hovered: false,
            remaining: AUTO_DISMISS_DURATION,
            total: AUTO_DISMISS_DURATION,
            last_tick: Instant::now(),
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
        self.last_tick = Instant::now();
        if started {
            // 短暂展示「已开始录制」反馈后自动收起，进入后台静默录制（托盘图标已切为红点录制态）
            self.phase = CardPhase::StartedFeedback;
            self.hovered = false;
            self.remaining = STARTED_FEEDBACK_DURATION;
            self.total = STARTED_FEEDBACK_DURATION;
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

        div()
            .id("meeting-reminder-card")
            .size_full()
            .bg(rgb(p.chassis_bg))
            .text_color(rgb(p.text_primary))
            .font_family(FONT_UI)
            .border_1()
            .border_color(if self.phase == CardPhase::StartedFeedback {
                rgba(p.accent_border)
            } else {
                rgb(p.grid_line).into()
            })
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
            // 底部 3px 自动收起倒计时进度条（悬停暂停时弱化提示）
            .child(
                div()
                    .w_full()
                    .h(px(3.0))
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
            .w(px(8.0))
            .h(px(8.0))
            .rounded_full()
            .bg(rgb(p.accent));
        let status_dot = if self.phase == CardPhase::StartedFeedback {
            status_dot
                .with_animation(
                    "reminder-rec-pulse",
                    Animation::new(Duration::from_millis(1200))
                        .repeat()
                        .with_easing(pulsating_between(0.35, 1.0))
                        .with_max_fps(24.0),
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
                                    .font_family(FONT_MONO)
                                    .font_features(tnum())
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(p.accent))
                                    .child(code),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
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
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(p.panel_hover)))
                            .active(move |s| s.bg(rgb(p.well_bg)))
                            .on_click(cx.listener(|this, _, window, _| {
                                this.on_dismiss_clicked(window);
                            }))
                            .child(icon(ICON_CLOSE, 13.5, p.text_secondary)),
                    ),
            )
            .when(self.phase == CardPhase::Prompt, |el| {
                el.child(
                    div()
                        .pl(px(16.0))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .font_features(tnum())
                                .text_size(px(11.5))
                                .text_color(rgb(p.text_secondary))
                                .child(format_code(format)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(p.text_muted))
                                .child("·"),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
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
                        .rounded(px(5.0))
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
                                .bg(rgb(0xFAF9F6)),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFAF9F6))
                                .child("一键开始录制"),
                        ),
                )
                .child(
                    div()
                        .id("btn-reminder-ignore")
                        .h(px(36.0))
                        .px_3p5()
                        .rounded(px(5.0))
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
                                .text_size(px(12.5))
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
                        .child(icon(ICON_CHECK, 14.0, p.accent))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.text_primary))
                                .child(format!("正在后台录制 {} 音频", self.meeting.app_name)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(p.text_secondary))
                        .child("托盘图标已切换为红点态，点击托盘可随时查看或停止"),
                )
                .into_any_element(),
            CardPhase::Error(msg) => div()
                .text_size(px(12.5))
                .text_color(rgb(p.err_fg))
                .child(msg.clone())
                .into_any_element(),
        }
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
