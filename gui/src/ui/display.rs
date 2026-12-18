use crate::audio::OutputFormat;
use crate::platform::{format_hms_parts, format_size};
use crate::ui::components::{format_code, keycap};
use crate::ui::motion::{
    DURATION_STATE_MS, MeterBallistics, enter_animation, recording_pulse_animation,
};
use crate::ui::tokens::{
    OLED_ACCENT, OLED_GRID_SUBTLE, OLED_HAIRLINE, OLED_SEG_AMBER, OLED_SEG_NOMINAL, OLED_SEG_OFF,
    OLED_SEG_SUCCESS, OLED_TEXT_BRIGHT, OLED_TEXT_COLON, OLED_TEXT_COLON_STANDBY, OLED_TEXT_MUTED,
    OLED_TEXT_STANDBY, OLED_WAVE_ACTIVE, OLED_WAVE_FROZEN, OLED_WAVE_HISTORY, OLED_WAVE_IDLE,
    Palette, RADIUS_OLED, RADIUS_SM, TEXT_CAPTION, TEXT_LABEL, TEXT_TIMECODE, font_mono, font_ui,
    lerp_rgb, oled_inset_shadows,
};
use gpui::{AnimationExt as _, FontWeight, div, prelude::*, px, rgb, rgba};

const METER_SEGMENTS: usize = 24;
const ESC_DOUBLE_PRESS_WINDOW_SECS: f32 = 2.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MicChannelState {
    Active,
    MutedByUser,
    Unavailable,
}

/// 凹陷式 OLED 实时遥测视窗（时间码第一视觉焦点 + 48 柱实时/冻结波形 + 双路 24 段 LED 电平表）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_oled_viewport(
    p: Palette,
    is_recording: bool,
    has_pending: bool,
    has_saved: bool,
    format: OutputFormat,
    mic_state: MicChannelState,
    elapsed_secs: f64,
    live_bytes: u64,
    sys_meter: MeterBallistics,
    mic_meter: MeterBallistics,
    waveform: &[f32],
    esc_remaining: Option<f32>,
) -> impl IntoElement {
    let (status_code, status_dot_color, status_text_color) = if is_recording {
        ("REC", OLED_ACCENT, OLED_ACCENT)
    } else if has_pending {
        ("HOLD", OLED_SEG_AMBER, OLED_SEG_AMBER)
    } else if has_saved {
        ("SAVED", OLED_SEG_SUCCESS, OLED_SEG_SUCCESS)
    } else {
        ("STBY", OLED_SEG_OFF, OLED_TEXT_MUTED)
    };

    let right_readout = if is_recording {
        format!("~{}", format_size(live_bytes))
    } else if has_pending {
        format_size(live_bytes)
    } else {
        match mic_state {
            MicChannelState::Active => "SYS + MIC".to_string(),
            MicChannelState::MutedByUser => "SYS ONLY".to_string(),
            MicChannelState::Unavailable => "SYS · NO MIC".to_string(),
        }
    };

    let oled_dot = div()
        .w(px(6.5))
        .h(px(6.5))
        .rounded_full()
        .bg(rgb(status_dot_color));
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

    let (hh, mm, ss) = format_hms_parts(elapsed_secs);
    // 百小时以上稍微收窄字号避免时间码裁切
    let timecode_size = if hh.len() > 2 {
        TEXT_TIMECODE - 6.0
    } else {
        TEXT_TIMECODE
    };
    let digit_color = if is_recording || has_pending {
        OLED_TEXT_BRIGHT
    } else {
        OLED_TEXT_STANDBY
    };
    let colon_color = if is_recording || has_pending {
        OLED_TEXT_COLON
    } else {
        OLED_TEXT_COLON_STANDBY
    };

    let mic_enabled = mic_state == MicChannelState::Active;
    let meters_showing = is_recording || !sys_meter.is_settled() || !mic_meter.is_settled();

    div()
        .relative()
        .p_4()
        .rounded(px(RADIUS_OLED))
        .bg(rgb(p.oled_bg))
        .border_1()
        .border_color(if is_recording {
            rgba(p.accent_border)
        } else if has_pending {
            rgba(0xF59E0B55)
        } else {
            rgb(p.oled_border).into()
        })
        .shadow(oled_inset_shadows(p))
        .flex()
        .flex_col()
        .gap_2p5()
        // 顶行：状态码 · 格式码 | 右侧实时大小或通道模式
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
                        .child(oled_dot)
                        .child(
                            div()
                                .font(font_mono(FontWeight::BOLD))
                                .text_size(px(TEXT_CAPTION))
                                .text_color(rgb(status_text_color))
                                .child(status_code),
                        )
                        .child(
                            div()
                                .font(font_mono(FontWeight::NORMAL))
                                .text_size(px(TEXT_CAPTION))
                                .text_color(rgb(OLED_HAIRLINE))
                                .child("|"),
                        )
                        .child(
                            div()
                                .font(font_mono(FontWeight::MEDIUM))
                                .text_size(px(TEXT_CAPTION))
                                .text_color(rgb(OLED_TEXT_MUTED))
                                .child(format_code(format)),
                        ),
                )
                .child(
                    div()
                        .font(font_mono(FontWeight::MEDIUM))
                        .text_size(px(TEXT_CAPTION))
                        .text_color(if is_recording || has_pending {
                            rgb(OLED_TEXT_BRIGHT)
                        } else {
                            rgb(OLED_TEXT_MUTED)
                        })
                        .child(right_readout),
                ),
        )
        // 第一视觉焦点：50px 等宽分色冒号时间码
        .child(
            div()
                .py_0p5()
                .flex()
                .items_baseline()
                .justify_center()
                .font(font_mono(FontWeight::MEDIUM))
                .text_size(px(timecode_size))
                .line_height(px(timecode_size + 4.0))
                .child(div().text_color(rgb(digit_color)).child(hh))
                .child(div().px(px(1.0)).text_color(rgb(colon_color)).child(":"))
                .child(div().text_color(rgb(digit_color)).child(mm))
                .child(div().px(px(1.0)).text_color(rgb(colon_color)).child(":"))
                .child(div().text_color(rgb(digit_color)).child(ss)),
        )
        // 48 柱实时 / 冻结声波（含中心基准线、低对比参考刻度与最新采样强调）
        .child(render_oled_waveform(waveform, is_recording, has_pending))
        // 双路 24 段 LED 电平表 + 零高度抖动双按 Esc 覆盖确认条
        .child(
            div()
                .relative()
                .pt_2p5()
                .border_t_1()
                .border_color(rgb(OLED_HAIRLINE))
                .flex()
                .flex_col()
                .gap_1p5()
                .child(render_led_meter_row(
                    "SYS",
                    sys_meter,
                    is_recording,
                    meters_showing,
                    MeterChannelMode::Enabled,
                ))
                .child(render_led_meter_row(
                    "MIC",
                    if mic_enabled {
                        mic_meter
                    } else {
                        MeterBallistics::default()
                    },
                    is_recording && mic_enabled,
                    meters_showing && mic_enabled,
                    match mic_state {
                        MicChannelState::Active => MeterChannelMode::Enabled,
                        MicChannelState::MutedByUser => MeterChannelMode::Off,
                        MicChannelState::Unavailable => MeterChannelMode::Unavailable,
                    },
                ))
                // 首次按 Esc 时原位覆盖在电平区，不改变整体窗口高度、不推挤下方主按钮
                .when_some(esc_remaining, |el, rem| {
                    el.child(render_esc_overlay(p, rem))
                }),
        )
}

fn render_oled_waveform(bars: &[f32], is_recording: bool, is_frozen: bool) -> impl IntoElement {
    let total = bars.len().max(1);
    let show_bars = is_recording || is_frozen || bars.iter().any(|&v| v > 0.005);

    div()
        .relative()
        .h(px(52.0))
        .w_full()
        .flex()
        .items_center()
        // 极低对比度上下 25% 参考刻度线
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(13.0))
                .h(px(1.0))
                .bg(rgb(OLED_GRID_SUBTLE)),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(13.0))
                .h(px(1.0))
                .bg(rgb(OLED_GRID_SUBTLE)),
        )
        // 中心基准线
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(25.5))
                .h(px(1.0))
                .bg(rgb(OLED_HAIRLINE)),
        )
        // 48 柱声波主体
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(2.0))
                .children(bars.iter().enumerate().map(|(idx, &amp)| {
                    let clamped = amp.clamp(0.0, 1.0);
                    let height = if show_bars {
                        3.0 + clamped * 45.0
                    } else {
                        3.0
                    };
                    let recency = (idx + 1) as f32 / total as f32;
                    let is_write_head = is_recording && idx + 2 >= total;
                    let color = if !show_bars || clamped <= 0.025 {
                        if is_write_head {
                            lerp_rgb(OLED_WAVE_IDLE, OLED_ACCENT, 0.35)
                        } else {
                            OLED_WAVE_IDLE
                        }
                    } else if is_frozen {
                        lerp_rgb(OLED_WAVE_HISTORY, OLED_WAVE_FROZEN, recency)
                    } else if clamped > 0.72 || is_write_head {
                        OLED_ACCENT
                    } else {
                        // 左侧历史采样较柔和，右侧最新采样更明亮，建立清晰时间层次
                        lerp_rgb(OLED_WAVE_HISTORY, OLED_WAVE_ACTIVE, 0.35 + 0.65 * recency)
                    };
                    div()
                        .flex_1()
                        .h(px(height))
                        .rounded(px(1.0))
                        .bg(rgb(color))
                })),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeterChannelMode {
    Enabled,
    Off,
    Unavailable,
}

fn render_led_meter_row(
    tag: &'static str,
    meter: MeterBallistics,
    is_live: bool,
    show_ballistics: bool,
    mode: MeterChannelMode,
) -> impl IntoElement {
    let clamped = meter.display.clamp(0.0, 1.0);
    let peak = meter.peak.clamp(0.0, 1.0);
    let pct = (clamped * 100.0).round() as u32;
    let enabled = mode == MeterChannelMode::Enabled;

    let lit_count = if show_ballistics && enabled && clamped > 0.01 {
        ((clamped * METER_SEGMENTS as f32).ceil() as usize).clamp(1, METER_SEGMENTS)
    } else {
        0
    };
    let peak_idx = if show_ballistics && enabled && peak > 0.04 {
        Some(((peak * METER_SEGMENTS as f32).ceil() as usize).clamp(1, METER_SEGMENTS) - 1)
    } else {
        None
    };

    let readout = match mode {
        MeterChannelMode::Off => "OFF".to_string(),
        MeterChannelMode::Unavailable => "N/A".to_string(),
        MeterChannelMode::Enabled => {
            if is_live {
                format!("{pct:>3}%")
            } else {
                " --".to_string()
            }
        }
    };

    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(28.0))
                .flex_none()
                .font(font_mono(FontWeight::SEMIBOLD))
                .text_size(px(TEXT_CAPTION))
                .text_color(if is_live {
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
                    } else if ratio > 0.92 {
                        OLED_ACCENT
                    } else if ratio > 0.78 {
                        OLED_SEG_AMBER
                    } else if is_peak_hold {
                        OLED_TEXT_BRIGHT
                    } else {
                        OLED_SEG_NOMINAL
                    };
                    div()
                        .flex_1()
                        .h(px(7.5))
                        .rounded(px(1.0))
                        .bg(rgb(color))
                })),
        )
        .child(
            div()
                .w(px(36.0))
                .flex_none()
                .flex()
                .justify_end()
                .font(font_mono(FontWeight::MEDIUM))
                .text_size(px(TEXT_CAPTION))
                .text_color(if is_live && pct > 92 {
                    rgb(OLED_ACCENT)
                } else if is_live {
                    rgb(OLED_TEXT_STANDBY)
                } else {
                    rgb(OLED_TEXT_MUTED)
                })
                .child(readout),
        )
}

/// 零高度抖动双按 Esc 确认条：在 OLED 底部原位淡入覆盖，包含 2 秒线性倒计时进度条。
fn render_esc_overlay(p: Palette, remaining_secs: f32) -> impl IntoElement {
    let ratio = (remaining_secs / ESC_DOUBLE_PRESS_WINDOW_SECS).clamp(0.0, 1.0);
    div()
        .absolute()
        .inset_0()
        .top(px(4.0))
        .rounded(px(RADIUS_SM))
        .overflow_hidden()
        .bg(rgba(0x16171AF2))
        .border_1()
        .border_color(rgba(p.accent_border))
        .flex()
        .flex_col()
        .justify_between()
        .with_animation(
            "esc-overlay-enter",
            enter_animation(DURATION_STATE_MS),
            |el, t| el.opacity(t),
        )
        .child(
            div()
                .flex_1()
                .px_2p5()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(keycap(Palette::for_theme(crate::state::ThemeMode::Obsidian), "ESC"))
                        .child(
                            div()
                                .font(font_ui(FontWeight::MEDIUM))
                                .text_size(px(TEXT_LABEL))
                                .text_color(rgb(OLED_TEXT_BRIGHT))
                                .child("再按一次 Esc 停止录音"),
                        ),
                )
                .child(
                    div()
                        .font(font_mono(FontWeight::BOLD))
                        .text_size(px(TEXT_LABEL))
                        .text_color(rgb(OLED_ACCENT))
                        .child(format!("{remaining_secs:.1}s")),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(2.5))
                .bg(rgb(OLED_HAIRLINE))
                .child(div().h_full().w(gpui::relative(ratio)).bg(rgb(OLED_ACCENT))),
        )
}
