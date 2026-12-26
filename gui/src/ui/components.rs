use crate::audio::OutputFormat;
use crate::ui::motion::{spring_segment, spring_toggle};
use crate::ui::tokens::{
    Palette, RADIUS_MD, RADIUS_SM, TEXT_BODY, TEXT_CAPTION, TEXT_LABEL, focus_ring_shadows,
    font_mono, font_ui,
};
use gpui::{
    AnimationExt as _, AnyView, App, Context, FontWeight, Render, Role, SharedString,
    SpringAnimation, Window, div, prelude::*, px, rgb, rgba,
};

// ============================================================================
// 原生工业风悬浮提示（用于长设备名、长保存路径及图标按钮说明）
// ============================================================================

struct IndustrialTooltip {
    text: SharedString,
    palette: Palette,
}

impl Render for IndustrialTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2p5()
            .py_1()
            .max_w(px(340.0))
            .rounded(px(RADIUS_SM))
            .bg(rgb(self.palette.tooltip_bg))
            .border_1()
            .border_color(rgb(self.palette.tooltip_border))
            .font(font_ui(FontWeight::NORMAL))
            .text_size(px(TEXT_CAPTION))
            .text_color(rgb(self.palette.tooltip_fg))
            .child(self.text.clone())
    }
}

pub(crate) fn tooltip_view(
    p: Palette,
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |_window, cx| {
        let text = text.clone();
        cx.new(|_| IndustrialTooltip { text, palette: p }).into()
    }
}

// ============================================================================
// 硬件键帽、拨动开关与平滑滑动分段选择器
// ============================================================================

pub(crate) fn keycap(p: Palette, label: &'static str) -> impl IntoElement {
    div()
        .px_1p5()
        .py(px(2.0))
        .rounded(px(RADIUS_SM))
        .bg(rgb(p.keycap_bg))
        .border_1()
        .border_color(rgb(p.keycap_border))
        .font(font_mono(FontWeight::SEMIBOLD))
        .text_size(px(10.5))
        .text_color(rgb(p.text_primary))
        .child(label)
}

pub(crate) fn hardware_toggle(
    p: Palette,
    id: &'static str,
    aria_label: &'static str,
    on: bool,
    interactive: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let track_off = rgb(p.toggle_off);
    let track_on = rgb(p.toggle_on);
    let thumb_color = rgb(p.toggle_thumb);
    let spring_id = SharedString::from(format!("{id}-spring"));

    div()
        .id(id)
        .role(Role::Switch)
        .aria_label(aria_label)
        .flex_none()
        .w(px(36.0))
        .h(px(20.0))
        .rounded_full()
        .when(!interactive, |el| el.opacity(0.45))
        .when(interactive, |el| {
            el.tab_index(0)
                .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                .cursor_pointer()
                .hover(move |s| s.opacity(0.88))
                .active(move |s| s.opacity(0.76))
                .on_click(on_click)
        })
        .child(
            div()
                .size_full()
                .px(px(3.0))
                .rounded_full()
                .flex()
                .items_center()
                .with_spring(
                    spring_id,
                    SpringAnimation::new(spring_toggle()).to(on),
                    move |el, phase| {
                        let offset = phase.interpolate_clamped(0.0_f32, 16.0_f32);
                        let bg = phase.interpolate_clamped(track_off, track_on);
                        el.bg(bg).child(
                            div()
                                .ml(px(offset))
                                .w(px(14.0))
                                .h(px(14.0))
                                .rounded_full()
                                .bg(thumb_color),
                        )
                    },
                ),
        )
}

const SEGMENT_ITEM_WIDTH: f32 = 96.0;
const SEGMENT_GAP: f32 = 2.0;

/// MP3 / WAV 分段选择器：选中背板在选项间通过弹簧平滑滑动，文字颜色同步过渡。
pub(crate) fn format_segmented_control(
    p: Palette,
    format: OutputFormat,
    locked: bool,
    on_mp3: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    on_wav: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let is_wav = format == OutputFormat::Wav;
    let total_inner_w = SEGMENT_ITEM_WIDTH * 2.0 + SEGMENT_GAP;
    let active_fg = rgb(p.action_fg);
    let inactive_fg = rgb(p.text_secondary);

    div()
        .relative()
        .p(px(2.0))
        .rounded(px(RADIUS_MD))
        .bg(rgb(p.well_bg))
        .border_1()
        .border_color(rgb(p.grid_line))
        .when(locked, |el| el.opacity(0.58))
        .child(
            div()
                .relative()
                .w(px(total_inner_w))
                .h(px(28.0))
                .flex()
                .items_center()
                .gap(px(SEGMENT_GAP))
                // 底层平滑滑动选中背板
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .w(px(SEGMENT_ITEM_WIDTH))
                        .rounded(px(RADIUS_SM))
                        .bg(rgb(p.action_bg))
                        .with_spring(
                            "format-segment-thumb",
                            SpringAnimation::new(spring_segment()).to(is_wav),
                            |el, phase| {
                                let left =
                                    phase.interpolate_clamped(0.0_f32, SEGMENT_ITEM_WIDTH + SEGMENT_GAP);
                                el.left(px(left))
                            },
                        ),
                )
                // MP3 选项
                .child(
                    div()
                        .id("fmt-mp3")
                        .role(Role::RadioButton)
                        .aria_label("输出格式 MP3 48kHz")
                        .relative()
                        .w(px(SEGMENT_ITEM_WIDTH))
                        .h_full()
                        .rounded(px(RADIUS_SM))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font(font_mono(if !is_wav {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        }))
                        .text_size(px(TEXT_CAPTION))
                        .when(!locked, |el| {
                            el.tab_index(0)
                                .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                .cursor_pointer()
                                .hover(move |s| {
                                    if is_wav {
                                        s.bg(rgb(p.panel_hover))
                                    } else {
                                        s
                                    }
                                })
                                .on_click(on_mp3)
                        })
                        .with_spring(
                            "fmt-mp3-text",
                            SpringAnimation::new(spring_segment()).to(!is_wav),
                            move |el, phase| {
                                el.text_color(phase.interpolate_clamped(inactive_fg, active_fg))
                            },
                        )
                        .child("MP3 · 48K"),
                )
                // WAV 选项
                .child(
                    div()
                        .id("fmt-wav")
                        .role(Role::RadioButton)
                        .aria_label("输出格式 WAV 16kHz")
                        .relative()
                        .w(px(SEGMENT_ITEM_WIDTH))
                        .h_full()
                        .rounded(px(RADIUS_SM))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font(font_mono(if is_wav {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        }))
                        .text_size(px(TEXT_CAPTION))
                        .when(!locked, |el| {
                            el.tab_index(0)
                                .focus_visible(move |s| s.shadow(focus_ring_shadows(p)))
                                .cursor_pointer()
                                .hover(move |s| {
                                    if !is_wav {
                                        s.bg(rgb(p.panel_hover))
                                    } else {
                                        s
                                    }
                                })
                                .on_click(on_wav)
                        })
                        .with_spring(
                            "fmt-wav-text",
                            SpringAnimation::new(spring_segment()).to(is_wav),
                            move |el, phase| {
                                el.text_color(phase.interpolate_clamped(inactive_fg, active_fg))
                            },
                        )
                        .child("WAV · 16K"),
                ),
        )
}

pub(crate) fn render_warning_strip(p: Palette, warnings: &[String]) -> impl IntoElement {
    div()
        .px_3()
        .py_2()
        .rounded(px(RADIUS_MD))
        .bg(rgb(p.warn_bg))
        .border_1()
        .border_color(rgb(p.warn_border))
        .flex()
        .flex_col()
        .gap_1()
        .children(warnings.iter().map(|w| {
            div()
                .flex()
                .items_start()
                .gap_1p5()
                .child(
                    div()
                        .flex_none()
                        .font(font_mono(FontWeight::BOLD))
                        .text_size(px(TEXT_CAPTION))
                        .text_color(rgb(p.warn_fg))
                        .child("WARN"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font(font_ui(FontWeight::NORMAL))
                        .text_size(px(TEXT_LABEL))
                        .text_color(rgb(p.warn_fg))
                        .child(w.clone()),
                )
        }))
}

pub(crate) fn render_error_strip(p: Palette, msg: String) -> impl IntoElement {
    div()
        .px_3()
        .py_2()
        .rounded(px(RADIUS_MD))
        .bg(rgb(p.err_bg))
        .border_1()
        .border_color(rgba(p.err_border))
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
                .text_size(px(TEXT_BODY))
                .text_color(rgb(p.err_fg))
                .child(msg),
        )
}

pub(crate) fn format_code(fmt: OutputFormat) -> &'static str {
    match fmt {
        OutputFormat::Mp3 => "MP3 · 48K",
        OutputFormat::Wav => "WAV · 16K",
    }
}

pub(crate) fn format_short(fmt: OutputFormat) -> &'static str {
    match fmt {
        OutputFormat::Mp3 => "MP3",
        OutputFormat::Wav => "WAV",
    }
}
