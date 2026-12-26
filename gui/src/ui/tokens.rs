use crate::state::ThemeMode;
use gpui::{BoxShadow, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, point, px, rgba};
use std::sync::{Arc, LazyLock};

// ============================================================================
// 字体系统与 Typography Scale Tokens（原生 Windows 字体 + 可靠回退链）
// ============================================================================

/// 中文与通用 UI 主字体，回退至 Segoe UI Variable Text / Segoe UI。
pub(crate) const FONT_UI: &str = "Microsoft YaHei UI";
/// 精密读数、时间码、电平与快捷键等宽字体，回退至 Consolas。
pub(crate) const FONT_MONO: &str = "Cascadia Mono";

static TABULAR_NUMS: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".to_string(), 1)])));

static UI_FALLBACKS: LazyLock<FontFallbacks> = LazyLock::new(|| {
    FontFallbacks(Arc::new(vec![
        "Segoe UI Variable Text".to_string(),
        "Segoe UI".to_string(),
    ]))
});

static MONO_FALLBACKS: LazyLock<FontFallbacks> = LazyLock::new(|| {
    FontFallbacks(Arc::new(vec![
        "Consolas".to_string(),
        "Microsoft YaHei UI".to_string(),
    ]))
});

pub(crate) fn tnum() -> FontFeatures {
    TABULAR_NUMS.clone()
}

/// 构造 UI 字体对象（自动携带跨版本 Windows 字体回退链）。
pub(crate) fn font_ui(weight: FontWeight) -> Font {
    Font {
        family: FONT_UI.into(),
        features: FontFeatures::default(),
        fallbacks: Some(UI_FALLBACKS.clone()),
        weight,
        style: FontStyle::Normal,
    }
}

/// 构造精密等宽数字字体对象（启用 `tnum` 等宽数字，未安装 Cascadia Mono 时平滑回退 Consolas）。
pub(crate) fn font_mono(weight: FontWeight) -> Font {
    Font {
        family: FONT_MONO.into(),
        features: tnum(),
        fallbacks: Some(MONO_FALLBACKS.clone()),
        weight,
        style: FontStyle::Normal,
    }
}

// 统一字号阶梯（减少零碎相近字号，保持清晰视觉秩序）
pub(crate) const TEXT_TIMECODE: f32 = 50.0;
pub(crate) const TEXT_TIMECODE_COMPACT: f32 = 21.0;
pub(crate) const TEXT_ACTION: f32 = 14.5;
pub(crate) const TEXT_HEADING: f32 = 13.5;
pub(crate) const TEXT_BODY: f32 = 12.5;
pub(crate) const TEXT_LABEL: f32 = 12.0;
pub(crate) const TEXT_CAPTION: f32 = 11.0;
pub(crate) const TEXT_ENGRAVING: f32 = 10.0;

// ============================================================================
// Spacing & Radius Tokens（4px / 8px 工业间距网格）
// ============================================================================

pub(crate) const RADIUS_SM: f32 = 4.0;
pub(crate) const RADIUS_MD: f32 = 6.0;
pub(crate) const RADIUS_OLED: f32 = 8.0;

// ============================================================================
// Color Tokens：Field（拉丝铝浅色）与 Obsidian（炭黑深色）双主题色板
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Palette {
    pub chassis_bg: u32,
    pub panel_bg: u32,
    pub panel_hover: u32,
    pub well_bg: u32,
    pub oled_bg: u32,
    pub oled_border: u32,
    pub grid_line: u32,
    pub bevel_highlight: u32,
    pub bevel_shadow: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub keycap_bg: u32,
    pub keycap_border: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub accent_active: u32,
    pub accent_tint: u32,
    pub accent_border: u32,
    /// 橘红按钮底色上的高对比前景（WCAG AA >= 4.5:1）。
    pub on_accent_fg: u32,
    /// 机身/面板浅底上的橘红强调文字色（Field 下深橘，Obsidian 下保持 #FF4D00）。
    pub accent_text: u32,
    /// 机身/面板上的 HOLD 琥珀文字色（Field 下深琥珀 >= 4.5:1，Obsidian 下保持 #F59E0B）。
    pub hold_text: u32,
    pub action_bg: u32,
    pub action_hover: u32,
    pub action_active: u32,
    pub action_fg: u32,
    pub action_fg_muted: u32,
    pub toggle_on: u32,
    pub toggle_off: u32,
    pub toggle_thumb: u32,
    pub success_fg: u32,
    pub success_bg: u32,
    pub success_border: u32,
    pub warn_bg: u32,
    pub warn_border: u32,
    pub warn_fg: u32,
    pub err_bg: u32,
    pub err_border: u32,
    pub err_fg: u32,
    pub tooltip_bg: u32,
    pub tooltip_border: u32,
    pub tooltip_fg: u32,
}

impl Palette {
    pub(crate) fn for_theme(mode: ThemeMode) -> Self {
        match mode {
            // Field 拉丝铝亮色机身（WCAG AA 对比度：次级 >= 7.5:1，辅助 >= 5.0:1）
            ThemeMode::Field => Self {
                chassis_bg: 0xECEBE6,
                panel_bg: 0xE2E1DB,
                panel_hover: 0xD7D6CF,
                well_bg: 0xD7D5CD,
                oled_bg: 0x141518,
                oled_border: 0x2B2E36,
                grid_line: 0xCFCFC8,
                bevel_highlight: 0xFFFFFF88,
                bevel_shadow: 0x18181B18,
                text_primary: 0x18181B,
                text_secondary: 0x4A4A50,
                text_muted: 0x5E5E64,
                keycap_bg: 0xF5F4F0,
                keycap_border: 0xC4C3BB,
                accent: 0xFF4D00,
                accent_hover: 0xE84600,
                accent_active: 0xCC3D00,
                accent_tint: 0xFF4D001A,
                accent_border: 0xFF4D0066,
                on_accent_fg: 0x18181B,
                accent_text: 0xB03400,
                hold_text: 0x8A5600,
                action_bg: 0x18181B,
                action_hover: 0x2B2B30,
                action_active: 0x0F0F12,
                action_fg: 0xF5F4F0,
                action_fg_muted: 0xB4B3AD,
                toggle_on: 0x18181B,
                toggle_off: 0xBCBBB3,
                toggle_thumb: 0xF5F4F0,
                success_fg: 0x1E6B45,
                success_bg: 0xDFECE4,
                success_border: 0xA9CBB6,
                warn_bg: 0xEAE3D2,
                warn_border: 0xBD9F5A,
                warn_fg: 0x5C420E,
                err_bg: 0xF2DFD7,
                err_border: 0xFF4D0066,
                err_fg: 0x8F2800,
                tooltip_bg: 0x1A1B1F,
                tooltip_border: 0x323540,
                tooltip_fg: 0xF2F2F0,
            },
            // Obsidian 炭黑深色机身（克制低眩光层次，避免纯黑/刺眼纯白）
            ThemeMode::Obsidian => Self {
                chassis_bg: 0x16171A,
                panel_bg: 0x1E2025,
                panel_hover: 0x272A32,
                well_bg: 0x101114,
                oled_bg: 0x0E0F12,
                oled_border: 0x262932,
                grid_line: 0x2B2E36,
                bevel_highlight: 0xFFFFFF14,
                bevel_shadow: 0x00000055,
                text_primary: 0xECECE8,
                text_secondary: 0xA6AAB5,
                text_muted: 0x858994,
                keycap_bg: 0x24272F,
                keycap_border: 0x383C47,
                accent: 0xFF4D00,
                accent_hover: 0xFF5D17,
                accent_active: 0xD94100,
                accent_tint: 0xFF4D0024,
                accent_border: 0xFF4D0077,
                on_accent_fg: 0x18181B,
                accent_text: 0xFF4D00,
                hold_text: 0xF59E0B,
                action_bg: 0xECECE8,
                action_hover: 0xDCDCD6,
                action_active: 0xCBCBC5,
                action_fg: 0x141518,
                action_fg_muted: 0x52545C,
                toggle_on: 0xECECE8,
                toggle_off: 0x363A45,
                toggle_thumb: 0x16171A,
                success_fg: 0x7DC9A0,
                success_bg: 0x192820,
                success_border: 0x2E5340,
                warn_bg: 0x262116,
                warn_border: 0x846529,
                warn_fg: 0xECC980,
                err_bg: 0x2B1813,
                err_border: 0xFF4D0077,
                err_fg: 0xFFA480,
                tooltip_bg: 0x262932,
                tooltip_border: 0x3C404E,
                tooltip_fg: 0xF2F2F0,
            },
        }
    }

    /// 主题切换平滑过渡插值（`t ∈ [0.0, 1.0]`）。
    pub(crate) fn lerp(from: Self, to: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return from;
        }
        if t >= 1.0 {
            return to;
        }
        // 背景经过中灰时，插值后的文字会与背景同色而消失；文字在中点直接换色以全程保持可读
        let fg = |a: u32, b: u32| if t < 0.5 { a } else { b };
        Self {
            chassis_bg: lerp_rgb(from.chassis_bg, to.chassis_bg, t),
            panel_bg: lerp_rgb(from.panel_bg, to.panel_bg, t),
            panel_hover: lerp_rgb(from.panel_hover, to.panel_hover, t),
            well_bg: lerp_rgb(from.well_bg, to.well_bg, t),
            oled_bg: lerp_rgb(from.oled_bg, to.oled_bg, t),
            oled_border: lerp_rgb(from.oled_border, to.oled_border, t),
            grid_line: lerp_rgb(from.grid_line, to.grid_line, t),
            bevel_highlight: lerp_rgba(from.bevel_highlight, to.bevel_highlight, t),
            bevel_shadow: lerp_rgba(from.bevel_shadow, to.bevel_shadow, t),
            text_primary: fg(from.text_primary, to.text_primary),
            text_secondary: fg(from.text_secondary, to.text_secondary),
            text_muted: fg(from.text_muted, to.text_muted),
            keycap_bg: lerp_rgb(from.keycap_bg, to.keycap_bg, t),
            keycap_border: lerp_rgb(from.keycap_border, to.keycap_border, t),
            accent: lerp_rgb(from.accent, to.accent, t),
            accent_hover: lerp_rgb(from.accent_hover, to.accent_hover, t),
            accent_active: lerp_rgb(from.accent_active, to.accent_active, t),
            accent_tint: lerp_rgba(from.accent_tint, to.accent_tint, t),
            accent_border: lerp_rgba(from.accent_border, to.accent_border, t),
            on_accent_fg: fg(from.on_accent_fg, to.on_accent_fg),
            accent_text: fg(from.accent_text, to.accent_text),
            hold_text: fg(from.hold_text, to.hold_text),
            action_bg: lerp_rgb(from.action_bg, to.action_bg, t),
            action_hover: lerp_rgb(from.action_hover, to.action_hover, t),
            action_active: lerp_rgb(from.action_active, to.action_active, t),
            action_fg: fg(from.action_fg, to.action_fg),
            action_fg_muted: fg(from.action_fg_muted, to.action_fg_muted),
            toggle_on: lerp_rgb(from.toggle_on, to.toggle_on, t),
            toggle_off: lerp_rgb(from.toggle_off, to.toggle_off, t),
            toggle_thumb: lerp_rgb(from.toggle_thumb, to.toggle_thumb, t),
            success_fg: fg(from.success_fg, to.success_fg),
            success_bg: lerp_rgb(from.success_bg, to.success_bg, t),
            success_border: lerp_rgb(from.success_border, to.success_border, t),
            warn_bg: lerp_rgb(from.warn_bg, to.warn_bg, t),
            warn_border: lerp_rgb(from.warn_border, to.warn_border, t),
            warn_fg: fg(from.warn_fg, to.warn_fg),
            err_bg: lerp_rgb(from.err_bg, to.err_bg, t),
            err_border: lerp_rgba(from.err_border, to.err_border, t),
            err_fg: fg(from.err_fg, to.err_fg),
            tooltip_bg: lerp_rgb(from.tooltip_bg, to.tooltip_bg, t),
            tooltip_border: lerp_rgb(from.tooltip_border, to.tooltip_border, t),
            tooltip_fg: fg(from.tooltip_fg, to.tooltip_fg),
        }
    }
}

pub(crate) fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let r = (((a >> 16) & 0xFF) as f32 + ((((b >> 16) & 0xFF) as f32) - (((a >> 16) & 0xFF) as f32)) * t)
        .round()
        .clamp(0.0, 255.0) as u32;
    let g = (((a >> 8) & 0xFF) as f32 + ((((b >> 8) & 0xFF) as f32) - (((a >> 8) & 0xFF) as f32)) * t)
        .round()
        .clamp(0.0, 255.0) as u32;
    let bl = ((a & 0xFF) as f32 + (((b & 0xFF) as f32) - ((a & 0xFF) as f32)) * t)
        .round()
        .clamp(0.0, 255.0) as u32;
    (r << 16) | (g << 8) | bl
}

pub(crate) fn lerp_rgba(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let r = (((a >> 24) & 0xFF) as f32 + ((((b >> 24) & 0xFF) as f32) - (((a >> 24) & 0xFF) as f32)) * t)
        .round()
        .clamp(0.0, 255.0) as u32;
    let g = (((a >> 16) & 0xFF) as f32 + ((((b >> 16) & 0xFF) as f32) - (((a >> 16) & 0xFF) as f32)) * t)
        .round()
        .clamp(0.0, 255.0) as u32;
    let bl = (((a >> 8) & 0xFF) as f32 + ((((b >> 8) & 0xFF) as f32) - (((a >> 8) & 0xFF) as f32)) * t)
        .round()
        .clamp(0.0, 255.0) as u32;
    let al = ((a & 0xFF) as f32 + (((b & 0xFF) as f32) - ((a & 0xFF) as f32)) * t)
        .round()
        .clamp(0.0, 255.0) as u32;
    (r << 24) | (g << 16) | (bl << 8) | al
}

/// OLED 屏幕微内嵌凹陷阴影组（顶部微暗内影 + 底部极细机身反光）。
pub(crate) fn oled_inset_shadows(p: Palette) -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: rgba(0x00000052).into(),
            offset: point(px(0.0), px(1.5)),
            blur_radius: px(4.0),
            spread_radius: px(0.0),
            inset: true,
        },
        BoxShadow {
            color: rgba(p.bevel_highlight).into(),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(0.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// 物理主录音键的克制实体深度阴影（按压时收缩阴影并收敛偏移）。
pub(crate) fn tactile_record_shadows(pressed: bool) -> Vec<BoxShadow> {
    if pressed {
        vec![
            BoxShadow {
                color: rgba(0x0000002E).into(),
                offset: point(px(0.0), px(1.0)),
                blur_radius: px(2.0),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: rgba(0x00000024).into(),
                offset: point(px(0.0), px(1.0)),
                blur_radius: px(2.0),
                spread_radius: px(0.0),
                inset: true,
            },
        ]
    } else {
        vec![
            BoxShadow {
                color: rgba(0x00000038).into(),
                offset: point(px(0.0), px(3.0)),
                blur_radius: px(6.0),
                spread_radius: px(-1.0),
                inset: false,
            },
            BoxShadow {
                color: rgba(0xFFFFFF38).into(),
                offset: point(px(0.0), px(1.0)),
                blur_radius: px(0.0),
                spread_radius: px(0.0),
                inset: true,
            },
        ]
    }
}

/// 机身环形凹槽内阴影，强化主按键下沉座舱的触感。
pub(crate) fn tactile_well_shadows(p: Palette) -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: rgba(p.bevel_shadow).into(),
            offset: point(px(0.0), px(1.5)),
            blur_radius: px(3.0),
            spread_radius: px(0.0),
            inset: true,
        },
        BoxShadow {
            color: rgba(p.bevel_highlight).into(),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(0.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// 键盘导航 `:focus-visible` 外框焦点环（无布局位移）。
pub(crate) fn focus_ring_shadows(p: Palette) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: gpui::rgb(p.accent).into(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(2.0),
        inset: false,
    }]
}

// OLED 内部恒定高对比度读数色板
pub(crate) const OLED_TEXT_BRIGHT: u32 = 0xF4F4F1;
pub(crate) const OLED_TEXT_STANDBY: u32 = 0xD6D8DE;
pub(crate) const OLED_TEXT_COLON: u32 = 0x8F94A2;
pub(crate) const OLED_TEXT_COLON_STANDBY: u32 = 0x7A7F8D;
pub(crate) const OLED_TEXT_MUTED: u32 = 0x8A8F9D;
pub(crate) const OLED_HAIRLINE: u32 = 0x242730;
pub(crate) const OLED_GRID_SUBTLE: u32 = 0x1C1F27;
pub(crate) const OLED_WAVE_IDLE: u32 = 0x2A2E38;
pub(crate) const OLED_WAVE_HISTORY: u32 = 0x7E838F;
pub(crate) const OLED_WAVE_ACTIVE: u32 = 0xECECE8;
pub(crate) const OLED_WAVE_FROZEN: u32 = 0xAEB3BE;
pub(crate) const OLED_SEG_OFF: u32 = 0x23262F;
pub(crate) const OLED_SEG_NOMINAL: u32 = 0x9BC2A8;
pub(crate) const OLED_SEG_AMBER: u32 = 0xF59E0B;
pub(crate) const OLED_SEG_SUCCESS: u32 = 0x6EC497;
pub(crate) const OLED_ACCENT: u32 = 0xFF4D00;

#[cfg(test)]
mod tests {
    use super::*;

    fn srgb_channel_to_linear(c: u8) -> f64 {
        let v = c as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }

    fn relative_luminance(rgb_hex: u32) -> f64 {
        let r = ((rgb_hex >> 16) & 0xFF) as u8;
        let g = ((rgb_hex >> 8) & 0xFF) as u8;
        let b = (rgb_hex & 0xFF) as u8;
        0.2126 * srgb_channel_to_linear(r)
            + 0.7152 * srgb_channel_to_linear(g)
            + 0.0722 * srgb_channel_to_linear(b)
    }

    fn contrast_ratio(fg: u32, bg: u32) -> f64 {
        let l1 = relative_luminance(fg);
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn test_wcag_aa_contrast_both_themes() {
        for mode in [ThemeMode::Field, ThemeMode::Obsidian] {
            let p = Palette::for_theme(mode);
            let pairs: &[(&str, u32, u32)] = &[
                ("text_primary on chassis", p.text_primary, p.chassis_bg),
                ("text_secondary on chassis", p.text_secondary, p.chassis_bg),
                ("text_muted on chassis", p.text_muted, p.chassis_bg),
                ("text_primary on panel", p.text_primary, p.panel_bg),
                ("text_secondary on panel", p.text_secondary, p.panel_bg),
                ("on_accent_fg on accent", p.on_accent_fg, p.accent),
                ("accent_text on chassis", p.accent_text, p.chassis_bg),
                ("accent_text on panel", p.accent_text, p.panel_bg),
                ("hold_text on chassis", p.hold_text, p.chassis_bg),
                ("hold_text on panel", p.hold_text, p.panel_bg),
                ("action_fg on action_bg", p.action_fg, p.action_bg),
                ("success_fg on success_bg", p.success_fg, p.success_bg),
                ("warn_fg on warn_bg", p.warn_fg, p.warn_bg),
                ("err_fg on err_bg", p.err_fg, p.err_bg),
                ("tooltip_fg on tooltip_bg", p.tooltip_fg, p.tooltip_bg),
                ("OLED accent on oled_bg", OLED_ACCENT, p.oled_bg),
            ];
            for &(label, fg, bg) in pairs {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "[{mode:?}] {label} contrast {ratio:.2} < 4.50 (fg=0x{fg:06X}, bg=0x{bg:06X})"
                );
            }
        }
    }
}
