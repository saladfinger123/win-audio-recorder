use crate::audio::OutputFormat;
use crate::platform::format_size;
use crate::ui::components::{format_code, keycap};
use crate::ui::fx::{
    DigitRollSnapshot, DigitSlotView, OledWaveformRenderState, Spark, paint_oled_fx_overlay,
    paint_oled_waveform,
};
use crate::ui::motion::{
    DURATION_STATE_MS, MeterBallistics, ease_out_cubic, enter_animation, recording_pulse_animation,
};
use crate::ui::tokens::{
    OLED_ACCENT, OLED_HAIRLINE, OLED_SEG_AMBER, OLED_SEG_NOMINAL, OLED_SEG_OFF, OLED_SEG_SUCCESS,
    OLED_TEXT_BRIGHT, OLED_TEXT_COLON, OLED_TEXT_COLON_STANDBY, OLED_TEXT_MUTED, OLED_TEXT_STANDBY,
    Palette, RADIUS_OLED, RADIUS_SM, TEXT_CAPTION, TEXT_LABEL, TEXT_TIMECODE, font_mono, font_ui,
    oled_inset_shadows,
};
use gpui::{AnimationExt as _, FontWeight, canvas, div, prelude::*, px, rgb, rgba};
use std::cell::Cell;
use std::rc::Rc;

const METER_SEGMENTS: usize = 24;
const ESC_DOUBLE_PRESS_WINDOW_SECS: f32 = 2.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MicChannelState {
    Active,
    MutedByUser,
    Unavailable,
}

/// 凹陷式 OLED 实时遥测视窗（时间码第一视觉焦点 + 48 柱实时/余辉/封存声波 + 双路 24 段 LED 电平表 + 火花/汇聚叠加层）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_oled_viewport(
    p: Palette,
    is_recording: bool,
    has_pending: bool,
    has_saved: bool,
    format: OutputFormat,
    mic_state: MicChannelState,
    timecode: DigitRollSnapshot,
    live_bytes: u64,
    sys_meter: MeterBallistics,
    mic_meter: MeterBallistics,
    waveform_fx: OledWaveformRenderState,
    sparks: Vec<Spark>,
    oled_wave_origin: Rc<Cell<(f32, f32)>>,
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

    // 百小时以上稍微收窄字号避免时间码裁切
    let timecode_size = if timecode.hh_len > 2 {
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
    let boot_t = waveform_fx.boot_t;
    let save_t = waveform_fx.save_t;
    let reduce_motion = waveform_fx.reduce_motion;
    let wf_abs_center = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
    let wf_abs_center_for_wave = Rc::clone(&wf_abs_center);
    let wf_abs_center_for_overlay = Rc::clone(&wf_abs_center);
    let oled_wave_origin_for_overlay = Rc::clone(&oled_wave_origin);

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
        // 第一视觉焦点：50px 等宽分色冒号时间码（M6 仅变化位 180ms 向上滚动换位）
        .child(
            div()
                .py_0p5()
                .flex()
                .items_center()
                .justify_center()
                .child(render_rolling_timecode(
                    timecode,
                    timecode_size,
                    timecode_size + 4.0,
                    digit_color,
                    colon_color,
                    1.0,
                )),
        )
        // 48 柱实时 / 余辉 / 封存声波（单 canvas 绘制，含中心基准线、亚像素滚屏、残影与扫描线）
        .child(render_oled_waveform(waveform_fx, wf_abs_center_for_wave))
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
                    boot_t,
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
                    boot_t,
                ))
                // 首次按 Esc 时原位覆盖在电平区，不改变整体窗口高度、不推挤下方主按钮
                .when_some(esc_remaining, |el, rem| {
                    el.child(render_esc_overlay(p, rem))
                }),
        )
        // 非交互效果叠加画布：M4 瞬态火花 + M5 保存绿色光点落向下方回执
        .child(
            canvas(
                move |oled_bounds, _, _| {
                    let (wf_right, wf_cy) = wf_abs_center_for_overlay.get();
                    if wf_cy > 0.0 {
                        let local_x = (wf_right - f32::from(oled_bounds.origin.x) - 2.0)
                            .clamp(16.0, f32::from(oled_bounds.size.width) - 4.0);
                        let local_y = (wf_cy - f32::from(oled_bounds.origin.y))
                            .clamp(16.0, f32::from(oled_bounds.size.height) - 16.0);
                        oled_wave_origin_for_overlay.set((local_x, local_y));
                        local_y
                    } else {
                        132.0_f32
                    }
                },
                move |bounds, wave_center_y, window, _| {
                    paint_oled_fx_overlay(
                        bounds,
                        &sparks,
                        save_t,
                        wave_center_y,
                        reduce_motion,
                        window,
                    );
                },
            )
            .absolute()
            .inset_0(),
        )
}

fn render_digit_cell(
    slot: DigitSlotView,
    digit_w: f32,
    line_height: f32,
    digit_color: u32,
) -> impl IntoElement {
    let cell = div()
        .relative()
        .w(px(digit_w))
        .h(px(line_height))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(digit_color));

    if let Some(raw_t) = slot.roll_t {
        let t = ease_out_cubic(raw_t);
        let travel = line_height * 0.62;
        cell.child(
            div()
                .absolute()
                .inset_0()
                .top(px(-t * travel))
                .opacity((1.0 - t).clamp(0.0, 1.0))
                .flex()
                .items_center()
                .justify_center()
                .child(slot.prev.to_string()),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .top(px((1.0 - t) * travel))
                .opacity(t.clamp(0.0, 1.0))
                .flex()
                .items_center()
                .justify_center()
                .child(slot.curr.to_string()),
        )
        .into_any_element()
    } else {
        cell.child(slot.curr.to_string()).into_any_element()
    }
}

/// M6 共享滚动时间码组件（主窗口 OLED 与迷你条共用）：变化位 180ms 向上滚动换位，未变位静止。
pub(crate) fn render_rolling_timecode(
    snapshot: DigitRollSnapshot,
    font_size: f32,
    line_height: f32,
    digit_color: u32,
    colon_color: u32,
    colon_pad_x: f32,
) -> impl IntoElement {
    let digit_w = (font_size * 0.62).ceil();
    let colon = move || {
        div()
            .h(px(line_height))
            .px(px(colon_pad_x))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(colon_color))
            .child(":")
    };

    div()
        .flex()
        .items_center()
        .font(font_mono(FontWeight::MEDIUM))
        .text_size(px(font_size))
        .line_height(px(line_height))
        .children(
            snapshot
                .hh()
                .iter()
                .copied()
                .map(|s| render_digit_cell(s, digit_w, line_height, digit_color)),
        )
        .child(colon())
        .children(
            snapshot
                .mm()
                .iter()
                .copied()
                .map(|s| render_digit_cell(s, digit_w, line_height, digit_color)),
        )
        .child(colon())
        .children(
            snapshot
                .ss()
                .iter()
                .copied()
                .map(|s| render_digit_cell(s, digit_w, line_height, digit_color)),
        )
}

fn render_oled_waveform(
    state: OledWaveformRenderState,
    wf_abs_center: Rc<Cell<(f32, f32)>>,
) -> impl IntoElement {
    div()
        .relative()
        .h(px(52.0))
        .w_full()
        .child(
            canvas(
                move |bounds, _, _| {
                    wf_abs_center.set((
                        f32::from(bounds.right()),
                        f32::from(bounds.center().y),
                    ));
                },
                move |bounds, _, window, _| {
                    paint_oled_waveform(bounds, state, window);
                },
            )
            .size_full(),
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
    boot_t: Option<f32>,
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
                    let boot_sweep = boot_t
                        .is_some_and(|bt| (ratio - (bt - 0.35) / 0.50).abs() < 0.09);
                    let color = if boot_sweep {
                        OLED_ACCENT
                    } else if !is_lit {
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
