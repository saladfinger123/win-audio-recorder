use crate::audio::WAVEFORM_BARS;
use crate::ui::motion::{
    AFTERGLOW_DECAY_PER_SEC, DURATION_BOOT_MS, DURATION_DISCARD_FADE_MS, DURATION_FREEZE_MS,
    DURATION_HALO_RETRACT_MS, DURATION_IGNITION_RING_DELAY_MS, DURATION_IGNITION_RING_MS,
    DURATION_SAVE_CONVERGE_MS, WAVEFORM_BAR_INTERVAL_SECS, WAVEFORM_FRAMES_PER_BAR, ease_in_quad,
    ease_out_cubic,
};
use crate::ui::tokens::{
    OLED_ACCENT, OLED_GRID_SUBTLE, OLED_HAIRLINE, OLED_SEG_AMBER, OLED_SEG_SUCCESS,
    OLED_WAVE_ACTIVE, OLED_WAVE_FROZEN, OLED_WAVE_HISTORY, OLED_WAVE_IDLE, lerp_rgb,
};
use gpui::{
    Background, Bounds, BoxShadow, ContentMask, Corners, Hsla, LineCap, LineJoin, PathBuilder,
    PathStyle, Pixels, StrokeOptions, Window, linear_color_stop, linear_gradient, point, px, quad,
    rgb, rgba, size,
};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::{Duration, Instant};

/// 粒子上限（严格固定容量，零堆分配）。
pub(crate) const MAX_SPARKS: usize = 24;

// ============================================================================
// 1. 纯逻辑事件时间轴（接收显式 now，便于确定性单测）
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FxEventKind {
    Boot,
    Ignition,
    Freeze,
    Save,
    Discard,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct FxEventTimeline {
    boot: Option<Instant>,
    ignition: Option<Instant>,
    freeze: Option<Instant>,
    save: Option<Instant>,
    discard: Option<Instant>,
}

impl FxEventTimeline {
    pub(crate) fn trigger(&mut self, kind: FxEventKind, now: Instant, reduce_motion: bool) {
        if reduce_motion {
            // 减少动态效果模式下不武装任何装饰事件，保持终态且零帧刷新
            match kind {
                FxEventKind::Boot => self.boot = None,
                FxEventKind::Ignition => {
                    self.ignition = None;
                    self.freeze = None;
                    self.save = None;
                    self.discard = None;
                }
                FxEventKind::Freeze => {
                    self.ignition = None;
                    self.freeze = None;
                    self.save = None;
                    self.discard = None;
                }
                FxEventKind::Save => {
                    self.ignition = None;
                    self.freeze = None;
                    self.save = None;
                    self.discard = None;
                }
                FxEventKind::Discard => {
                    self.ignition = None;
                    self.freeze = None;
                    self.save = None;
                    self.discard = None;
                }
            }
            return;
        }

        match kind {
            FxEventKind::Boot => {
                self.boot = Some(now);
            }
            FxEventKind::Ignition => {
                self.boot = None;
                self.ignition = Some(now);
                self.freeze = None;
                self.save = None;
                self.discard = None;
            }
            FxEventKind::Freeze => {
                self.ignition = None;
                self.freeze = Some(now);
                self.save = None;
                self.discard = None;
            }
            FxEventKind::Save => {
                self.ignition = None;
                self.freeze = None;
                self.save = Some(now);
                self.discard = None;
            }
            FxEventKind::Discard => {
                self.ignition = None;
                self.freeze = None;
                self.save = None;
                self.discard = Some(now);
            }
        }
    }

    pub(crate) fn clear_all(&mut self) {
        self.boot = None;
        self.ignition = None;
        self.freeze = None;
        self.save = None;
        self.discard = None;
    }

    fn slot(&self, kind: FxEventKind) -> Option<Instant> {
        match kind {
            FxEventKind::Boot => self.boot,
            FxEventKind::Ignition => self.ignition,
            FxEventKind::Freeze => self.freeze,
            FxEventKind::Save => self.save,
            FxEventKind::Discard => self.discard,
        }
    }

    fn total_duration_ms(kind: FxEventKind) -> u64 {
        match kind {
            FxEventKind::Boot => DURATION_BOOT_MS,
            FxEventKind::Ignition => DURATION_IGNITION_RING_DELAY_MS + DURATION_IGNITION_RING_MS,
            FxEventKind::Freeze => DURATION_FREEZE_MS.max(DURATION_HALO_RETRACT_MS),
            FxEventKind::Save => DURATION_SAVE_CONVERGE_MS,
            FxEventKind::Discard => DURATION_DISCARD_FADE_MS,
        }
    }

    /// 若事件仍在 `[0, duration_ms)` 窗口内，返回归一化进度 `0.0..1.0`。
    pub(crate) fn progress(&self, kind: FxEventKind, now: Instant, duration_ms: u64) -> Option<f32> {
        let start = self.slot(kind)?;
        if duration_ms == 0 {
            return None;
        }
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        let dur = duration_ms as f32 / 1000.0;
        if elapsed < dur {
            Some((elapsed / dur).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    /// 带延迟的子轨道进度（用于 M2 第二圈冲击环）。
    pub(crate) fn progress_delayed(
        &self,
        kind: FxEventKind,
        now: Instant,
        delay_ms: u64,
        duration_ms: u64,
    ) -> Option<f32> {
        let start = self.slot(kind)?;
        if duration_ms == 0 {
            return None;
        }
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        let delay = delay_ms as f32 / 1000.0;
        let dur = duration_ms as f32 / 1000.0;
        if elapsed >= delay && elapsed < delay + dur {
            Some(((elapsed - delay) / dur).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    /// 清理已过期的事件，返回刚刚结束的 `(save_just_ended, discard_just_ended)` 便于收尾清零波形。
    pub(crate) fn prune_expired(&mut self, now: Instant) -> (bool, bool) {
        let mut save_ended = false;
        let mut discard_ended = false;

        if self
            .boot
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::Boot)))
        {
            self.boot = None;
        }
        if self
            .ignition
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::Ignition)))
        {
            self.ignition = None;
        }
        if self
            .freeze
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::Freeze)))
        {
            self.freeze = None;
        }
        if self
            .save
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::Save)))
        {
            self.save = None;
            save_ended = true;
        }
        if self
            .discard
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::Discard)))
        {
            self.discard = None;
            discard_ended = true;
        }
        (save_ended, discard_ended)
    }

    pub(crate) fn is_any_active(&self, now: Instant) -> bool {
        [
            FxEventKind::Boot,
            FxEventKind::Ignition,
            FxEventKind::Freeze,
            FxEventKind::Save,
            FxEventKind::Discard,
        ]
        .into_iter()
        .any(|k| self.progress(k, now, Self::total_duration_ms(k)).is_some())
    }
}

// ============================================================================
// 2. 固定容量火花粒子系统（M4 写入头瞬态溅射，最多 24 个）
// ============================================================================

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Spark {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub life: f32,
    pub max_life: f32,
    pub radius: f32,
}

#[derive(Debug, Clone)]
pub(crate) struct SparkSystem {
    sparks: [Spark; MAX_SPARKS],
    len: usize,
    rng: u32,
}

impl Default for SparkSystem {
    fn default() -> Self {
        Self::with_seed(0xA53C_9E37)
    }
}

impl SparkSystem {
    pub(crate) fn with_seed(seed: u32) -> Self {
        Self {
            sparks: [Spark::default(); MAX_SPARKS],
            len: 0,
            rng: if seed == 0 { 0xA53C_9E37 } else { seed },
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_active(&self) -> bool {
        self.len > 0
    }

    pub(crate) fn sparks(&self) -> &[Spark] {
        &self.sparks[..self.len]
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    fn next_unit(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x as f32) / (u32::MAX as f32)
    }

    /// 检测到真实音频瞬态时在写入头发射 1–3 个火花（受固定容量 24 严格限制；reduce_motion 时不发射）。
    pub(crate) fn try_spawn_transient(
        &mut self,
        instant_peak: f32,
        smoothed_level: f32,
        origin_x: f32,
        origin_y: f32,
        reduce_motion: bool,
    ) -> usize {
        if reduce_motion {
            return 0;
        }
        let peak = instant_peak.clamp(0.0, 1.0);
        let smooth = smoothed_level.clamp(0.0, 1.0);
        if peak <= 0.45 || (peak - smooth) <= 0.07 {
            return 0;
        }
        let mut spawned = 0;
        for _ in 0..3 {
            if self.len >= MAX_SPARKS {
                break;
            }
            let r1 = self.next_unit();
            let r2 = self.next_unit();
            let r3 = self.next_unit();
            let max_life = 0.42 + r3 * 0.16;
            self.sparks[self.len] = Spark {
                x: origin_x,
                y: origin_y + (r1 - 0.5) * peak * 36.0,
                vx: -40.0 - r2 * 90.0,
                vy: (r3 - 0.5) * 90.0,
                life: max_life,
                max_life,
                radius: 1.4,
            };
            self.len += 1;
            spawned += 1;
        }
        spawned
    }

    /// 推进粒子位置与重力，回收生命耗尽的粒子。
    pub(crate) fn step(&mut self, dt_secs: f32) {
        let dt = dt_secs.clamp(0.0, 0.1);
        if dt <= 0.0 || self.len == 0 {
            return;
        }
        let mut write = 0;
        for read in 0..self.len {
            let mut s = self.sparks[read];
            s.life -= dt;
            if s.life > 0.0 {
                s.x += s.vx * dt;
                s.y += s.vy * dt;
                s.vy += 60.0 * dt;
                self.sparks[write] = s;
                write += 1;
            }
        }
        self.len = write;
    }
}

// ============================================================================
// 3. M4 亚像素波形滚屏 + 峰值残影跟踪器（基于真实音频帧计数，零漂移零跳变）
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct WaveformFxState {
    bars: [f32; WAVEFORM_BARS],
    ghost: [f32; WAVEFORM_BARS],
    scroll_phase: f32,
    last_bar_seq: Option<u64>,
    smoothed_peak: f32,
}

impl Default for WaveformFxState {
    fn default() -> Self {
        Self {
            bars: [0.0; WAVEFORM_BARS],
            ghost: [0.0; WAVEFORM_BARS],
            scroll_phase: 1.0,
            last_bar_seq: None,
            smoothed_peak: 0.0,
        }
    }
}

impl WaveformFxState {
    pub(crate) fn bars(&self) -> &[f32; WAVEFORM_BARS] {
        &self.bars
    }

    pub(crate) fn ghost(&self) -> &[f32; WAVEFORM_BARS] {
        &self.ghost
    }

    pub(crate) fn scroll_phase(&self) -> f32 {
        self.scroll_phase
    }

    pub(crate) fn reset_for_new_recording(&mut self) {
        self.bars = [0.0; WAVEFORM_BARS];
        self.ghost = [0.0; WAVEFORM_BARS];
        self.scroll_phase = 0.0;
        self.last_bar_seq = None;
        self.smoothed_peak = 0.0;
    }

    pub(crate) fn freeze(&mut self, snapshot: &[f32]) {
        copy_into_fixed(&mut self.bars, snapshot);
        self.ghost = self.bars;
        self.scroll_phase = 1.0;
        self.last_bar_seq = None;
    }

    pub(crate) fn clear_idle(&mut self) {
        self.bars = [0.0; WAVEFORM_BARS];
        self.ghost = [0.0; WAVEFORM_BARS];
        self.scroll_phase = 1.0;
        self.last_bar_seq = None;
        self.smoothed_peak = 0.0;
    }

    /// 录音中推进亚像素滚屏与峰值残影。
    /// 返回 `(new_bar_arrived, latest_peak, prev_smoothed_peak)`，供瞬态火花判定使用。
    pub(crate) fn sync_recording(
        &mut self,
        snapshot: &[f32],
        frames_written: u64,
        dt_secs: f32,
        reduce_motion: bool,
    ) -> (bool, f32, f32) {
        let dt = dt_secs.clamp(0.0, 0.1);
        let bar_seq = frames_written / WAVEFORM_FRAMES_PER_BAR;
        let mut arrived = false;

        match self.last_bar_seq {
            None => {
                self.last_bar_seq = Some(bar_seq);
                copy_into_fixed(&mut self.bars, snapshot);
                self.ghost = self.bars;
                self.scroll_phase = if reduce_motion { 1.0 } else { 0.0 };
            }
            Some(prev_seq) => {
                let shift = bar_seq.saturating_sub(prev_seq);
                if shift > 0 {
                    arrived = true;
                    self.last_bar_seq = Some(bar_seq);
                    let shift_usize = (shift as usize).min(WAVEFORM_BARS);
                    if shift_usize < WAVEFORM_BARS {
                        self.ghost.copy_within(shift_usize..WAVEFORM_BARS, 0);
                        for i in (WAVEFORM_BARS - shift_usize)..WAVEFORM_BARS {
                            self.ghost[i] = 0.0;
                        }
                    } else {
                        self.ghost = [0.0; WAVEFORM_BARS];
                    }
                    if reduce_motion {
                        self.scroll_phase = 1.0;
                    } else {
                        self.scroll_phase = (self.scroll_phase
                            + dt / WAVEFORM_BAR_INTERVAL_SECS
                            - shift as f32)
                            .clamp(0.0, 0.999);
                    }
                } else if reduce_motion {
                    self.scroll_phase = 1.0;
                } else {
                    self.scroll_phase =
                        (self.scroll_phase + dt / WAVEFORM_BAR_INTERVAL_SECS).clamp(0.0, 0.999);
                }
                copy_into_fixed(&mut self.bars, snapshot);
            }
        }

        if reduce_motion {
            self.ghost = self.bars;
        } else {
            let decay = dt * AFTERGLOW_DECAY_PER_SEC;
            for i in 0..WAVEFORM_BARS {
                self.ghost[i] = (self.ghost[i] - decay).max(self.bars[i]);
            }
        }

        let latest = self.bars[WAVEFORM_BARS - 1];
        let prev_smoothed = self.smoothed_peak;
        let alpha = 1.0 - (-dt / if latest > self.smoothed_peak { 0.025 } else { 0.16 }).exp();
        self.smoothed_peak += (latest - self.smoothed_peak) * alpha;

        (arrived, latest, prev_smoothed)
    }
}

fn copy_into_fixed(dst: &mut [f32; WAVEFORM_BARS], src: &[f32]) {
    dst.fill(0.0);
    if src.is_empty() {
        return;
    }
    let copy_len = src.len().min(WAVEFORM_BARS);
    let src_start = src.len() - copy_len;
    let dst_start = WAVEFORM_BARS - copy_len;
    for i in 0..copy_len {
        dst[dst_start + i] = src[src_start + i].clamp(0.0, 1.0);
    }
}

/// 纯函数：判断当前帧之后是否仍需调度下一帧重绘（确保待机/待保存/已保存/隐藏时零动画帧）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_request_fx_frame(
    window_visible: bool,
    is_recording: bool,
    reduce_motion: bool,
    timeline_active: bool,
    sparks_active: bool,
    theme_active: bool,
    meters_settling: bool,
    saved_highlight_active: bool,
    extra_fx_active: bool,
) -> bool {
    if !window_visible {
        return false;
    }
    if is_recording {
        // reduce_motion 下由 RecorderStore 33ms 轮询更新真实读数，不再额外启动 60fps 装饰帧
        return !reduce_motion;
    }
    if reduce_motion {
        // reduce_motion 下仅需等待 saved_recently 文本状态自动褪去（如有）
        return saved_highlight_active;
    }
    timeline_active
        || sparks_active
        || theme_active
        || meters_settling
        || saved_highlight_active
        || extra_fx_active
}

// ============================================================================
// 4. GPUI Canvas 绘制原语（零布局占用、不挂 hitbox）
// ============================================================================

#[derive(Clone, Copy)]
pub(crate) struct OledWaveformRenderState {
    pub bars: [f32; WAVEFORM_BARS],
    pub ghost: [f32; WAVEFORM_BARS],
    pub scroll_phase: f32,
    pub is_recording: bool,
    pub is_frozen: bool,
    pub reduce_motion: bool,
    pub boot_t: Option<f32>,
    pub ignition_t: Option<f32>,
    pub freeze_t: Option<f32>,
    pub save_t: Option<f32>,
    pub discard_t: Option<f32>,
}

fn hsla_from_rgb_alpha(hex: u32, alpha: f32) -> Hsla {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    rgba((hex << 8) | a).into()
}

/// 绘制 OLED 48 柱实时/余辉/封存/落盘波形（含 M1 展开基线与波峰、M2 点火扩散、M4 亚像素滚屏与上下渐变与残影、M5 琥珀扫描线与绿色汇聚与淡出）。
pub(crate) fn paint_oled_waveform(
    bounds: Bounds<Pixels>,
    state: OledWaveformRenderState,
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 2.0 || h <= 2.0 {
        return;
    }

    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let cy = oy + h * 0.5;

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 1. 低对比度 ±25% 参考刻度线
        let grid_alpha = match state.boot_t {
            Some(bt) => ease_out_cubic((bt / 0.45).clamp(0.0, 1.0)),
            None => 1.0,
        };
        if grid_alpha > 0.01 {
            let grid_bg: Background = hsla_from_rgb_alpha(OLED_GRID_SUBTLE, grid_alpha).into();
            for y_off in [13.0_f32, h - 14.0_f32] {
                window.paint_quad(quad(
                    Bounds::new(point(px(ox), px(oy + y_off)), size(px(w), px(1.0))),
                    px(0.0),
                    grid_bg,
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            }
        }

        // 2. 中心基准线（M1 开机时从中心向两侧展开）
        let base_ratio = match state.boot_t {
            Some(bt) => ease_out_cubic((bt / 0.45).clamp(0.0, 1.0)),
            None => 1.0,
        };
        let bw = w * base_ratio;
        if bw > 0.5 {
            window.paint_quad(quad(
                Bounds::new(
                    point(px(ox + (w - bw) * 0.5), px(cy - 0.5)),
                    size(px(bw), px(1.0)),
                ),
                px(0.0),
                rgb(OLED_HAIRLINE),
                px(0.0),
                gpui::transparent_black(),
                Default::default(),
            ));
        }

        // 3. 48 柱声波（47 可见槽位，首尾各 1 槽做亚像素滑入/滑出缓冲，零缺口零跳变）
        let visible_slots = (WAVEFORM_BARS - 1) as f32;
        let pitch = w / visible_slots;
        let bar_w = (pitch - 2.0).max(1.5);
        let phase = if state.is_recording && !state.reduce_motion {
            state.scroll_phase.clamp(0.0, 1.0)
        } else {
            1.0
        };

        let show_signal = state.is_recording
            || state.is_frozen
            || state.save_t.is_some()
            || state.discard_t.is_some();

        for i in 0..WAVEFORM_BARS {
            let raw_amp = if show_signal {
                state.bars[i].clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut k = 1.0_f32;
            let mut alpha = 1.0_f32;
            let mut x_local = (i as f32 - phase) * pitch + 1.0;

            let dist_from_center = ((i as f32 - 24.0).abs() / 24.0).clamp(0.0, 1.0);
            let recency = (i + 1) as f32 / WAVEFORM_BARS as f32;

            // M5 保存：波形向中心汇聚
            if let Some(sv) = state.save_t {
                let collapse = ease_out_cubic((sv * 1.5 - (1.0 - dist_from_center) * 0.4).clamp(0.0, 1.0));
                k = (1.0 - collapse).clamp(0.0, 1.0);
                let pull = ease_in_quad(sv) * 0.72;
                let target_x = w * 0.5 - bar_w * 0.5;
                x_local += (target_x - x_local) * pull;
                alpha = (1.0 - ease_in_quad((sv - 0.55).max(0.0) / 0.45)).clamp(0.0, 1.0);
            }

            // M5 不保存：波形压低淡出（无庆祝）
            if let Some(dp) = state.discard_t {
                k = (1.0 - dp * 0.65).clamp(0.0, 1.0);
                alpha = (1.0 - dp).clamp(0.0, 1.0);
            }

            // M2 点火波峰从中心向外点亮
            let ig_bump = if state.is_recording {
                state
                    .ignition_t
                    .map(|ig| (1.0 - (dist_from_center - ig * 1.2).abs() * 6.0).max(0.0) * 0.55)
                    .unwrap_or(0.0)
            } else {
                0.0
            };

            // M1 开机波峰从中心扩散
            let boot_bump = state
                .boot_t
                .map(|bt| (1.0 - (dist_from_center - bt * 1.6 + 0.4).abs() * 5.0).max(0.0) * 0.42)
                .unwrap_or(0.0);

            // 视口外跳过绘制
            if x_local + bar_w < -1.0 || x_local > w + 1.0 {
                continue;
            }

            // M4 峰值残影（先绘在主体柱后方）
            if state.is_recording && !state.reduce_motion {
                let g_val = state.ghost[i].clamp(0.0, 1.0);
                if g_val > raw_amp + 0.03 {
                    let g_h = 3.0 + g_val * 45.0;
                    window.paint_quad(quad(
                        Bounds::new(
                            point(px(ox + x_local), px(cy - g_h * 0.5)),
                            size(px(bar_w), px(g_h)),
                        ),
                        px(1.0),
                        hsla_from_rgb_alpha(OLED_ACCENT, 0.24),
                        px(0.0),
                        gpui::transparent_black(),
                        Default::default(),
                    ));
                }
            }

            let effective = (raw_amp * k).max(ig_bump).max(boot_bump);
            let bar_h = 3.0 + effective * 45.0;
            let bar_x = ox + x_local;
            let bar_top = cy - bar_h * 0.5;
            let is_write_head = state.is_recording && i + 2 >= WAVEFORM_BARS;

            if ig_bump > 0.01 || boot_bump > 0.01 {
                window.paint_quad(quad(
                    Bounds::new(point(px(bar_x), px(bar_top)), size(px(bar_w), px(bar_h))),
                    px(1.0),
                    hsla_from_rgb_alpha(OLED_ACCENT, alpha),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            } else if state.save_t.is_some() {
                let col = if raw_amp * k > 0.02 {
                    hsla_from_rgb_alpha(OLED_SEG_SUCCESS, alpha)
                } else {
                    hsla_from_rgb_alpha(OLED_WAVE_IDLE, alpha * 0.5)
                };
                window.paint_quad(quad(
                    Bounds::new(point(px(bar_x), px(bar_top)), size(px(bar_w), px(bar_h))),
                    px(1.0),
                    col,
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            } else if state.discard_t.is_some() {
                let col_hex = if raw_amp * k > 0.025 {
                    lerp_rgb(OLED_WAVE_HISTORY, OLED_WAVE_FROZEN, recency)
                } else {
                    OLED_WAVE_IDLE
                };
                window.paint_quad(quad(
                    Bounds::new(point(px(bar_x), px(bar_top)), size(px(bar_w), px(bar_h))),
                    px(1.0),
                    hsla_from_rgb_alpha(col_hex, alpha),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            } else if state.is_frozen {
                let col_hex = if raw_amp <= 0.025 {
                    OLED_WAVE_IDLE
                } else if let Some(fz) = state.freeze_t {
                    if recency <= fz {
                        lerp_rgb(OLED_WAVE_HISTORY, OLED_WAVE_FROZEN, recency)
                    } else {
                        OLED_WAVE_ACTIVE
                    }
                } else {
                    lerp_rgb(OLED_WAVE_HISTORY, OLED_WAVE_FROZEN, recency)
                };
                window.paint_quad(quad(
                    Bounds::new(point(px(bar_x), px(bar_top)), size(px(bar_w), px(bar_h))),
                    px(1.0),
                    rgb(col_hex),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            } else if state.is_recording && raw_amp > 0.025 {
                // M4 柱体上下端渐变（对称双半柱：上下端亮/橘红，中部柔和过渡）
                let mid_hex = lerp_rgb(OLED_WAVE_HISTORY, OLED_WAVE_ACTIVE, 0.35 + 0.65 * recency);
                let tip_hex = if raw_amp > 0.72 || is_write_head {
                    OLED_ACCENT
                } else {
                    OLED_WAVE_ACTIVE
                };
                let tip_color = hsla_from_rgb_alpha(tip_hex, if raw_amp > 0.72 || is_write_head { 1.0 } else { 0.62 + 0.38 * recency });
                let mid_color = hsla_from_rgb_alpha(mid_hex, 0.45 + 0.55 * recency);

                let half_h = bar_h * 0.5;
                // 上半柱：顶部 tip -> 中心 mid
                window.paint_quad(quad(
                    Bounds::new(point(px(bar_x), px(bar_top)), size(px(bar_w), px(half_h + 0.5))),
                    Corners {
                        top_left: px(1.0),
                        top_right: px(1.0),
                        bottom_left: px(0.0),
                        bottom_right: px(0.0),
                    },
                    linear_gradient(
                        180.0,
                        linear_color_stop(tip_color, 0.0),
                        linear_color_stop(mid_color, 1.0),
                    ),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
                // 下半柱：中心 mid -> 底部 tip
                window.paint_quad(quad(
                    Bounds::new(point(px(bar_x), px(cy)), size(px(bar_w), px(half_h))),
                    Corners {
                        top_left: px(0.0),
                        top_right: px(0.0),
                        bottom_left: px(1.0),
                        bottom_right: px(1.0),
                    },
                    linear_gradient(
                        180.0,
                        linear_color_stop(mid_color, 0.0),
                        linear_color_stop(tip_color, 1.0),
                    ),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            } else {
                let col_hex = if is_write_head {
                    lerp_rgb(OLED_WAVE_IDLE, OLED_ACCENT, 0.35)
                } else {
                    OLED_WAVE_IDLE
                };
                window.paint_quad(quad(
                    Bounds::new(point(px(bar_x), px(bar_top)), size(px(bar_w), px(bar_h))),
                    px(1.0),
                    rgb(col_hex),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            }
        }

        // 4. M5 停录琥珀扫描线（从左到右扫过波形并带 60px 拖尾渐变）
        if state.is_frozen && !state.reduce_motion {
            if let Some(fz) = state.freeze_t {
                let scan_x = ox + w * fz;
                let trail_w = 60.0_f32;
                window.paint_quad(quad(
                    Bounds::new(point(px(scan_x - trail_w), px(oy)), size(px(trail_w), px(h))),
                    px(0.0),
                    linear_gradient(
                        90.0,
                        linear_color_stop(hsla_from_rgb_alpha(OLED_SEG_AMBER, 0.0), 0.0),
                        linear_color_stop(hsla_from_rgb_alpha(OLED_SEG_AMBER, 0.36), 1.0),
                    ),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
                window.paint_quad(quad(
                    Bounds::new(point(px(scan_x - 0.75), px(oy)), size(px(1.5), px(h))),
                    px(0.0),
                    rgb(OLED_SEG_AMBER),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            }
        }
    });
}

/// OLED 顶层效果叠加画布：M4 瞬态火花 + M5 保存汇聚绿色光点落向下方回执。
pub(crate) fn paint_oled_fx_overlay(
    bounds: Bounds<Pixels>,
    sparks: &[Spark],
    save_t: Option<f32>,
    wave_center_y_from_top: f32,
    reduce_motion: bool,
    window: &mut Window,
) {
    if reduce_motion {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 1. M4 火花粒子
        for s in sparks {
            let ratio = (s.life / s.max_life.max(0.01)).clamp(0.0, 1.0);
            let alpha = (ratio * 1.4).clamp(0.0, 1.0);
            let d = s.radius * 2.0;
            let px_x = ox + s.x - s.radius;
            let px_y = oy + s.y - s.radius;
            let col = if ratio > 0.65 { 0xFF8A4C } else { OLED_ACCENT };
            window.paint_quad(quad(
                Bounds::new(point(px(px_x), px(px_y)), size(px(d), px(d))),
                px(s.radius),
                hsla_from_rgb_alpha(col, alpha),
                px(0.0),
                gpui::transparent_black(),
                Default::default(),
            ));
        }

        // 2. M5 保存汇聚绿色光点：从波形中点落向 OLED 下边缘（指向下方回执）
        if let Some(sv) = save_t {
            if sv > 0.36 && sv < 1.0 {
                let u = ((sv - 0.36) / 0.64).clamp(0.0, 1.0);
                let orb_cx = ox + w * 0.5;
                let start_y = oy + wave_center_y_from_top;
                let end_y = oy + h - 3.0;
                let orb_cy = start_y + (end_y - start_y) * ease_in_quad(u);
                let orb_alpha = (1.0 - u * 0.35).clamp(0.0, 1.0);
                let orb_r = 4.0 * (1.0 - u * 0.25);
                let orb_bounds = Bounds::new(
                    point(px(orb_cx - orb_r), px(orb_cy - orb_r)),
                    size(px(orb_r * 2.0), px(orb_r * 2.0)),
                );

                // 绿色柔光（BoxShadow）
                let glow = [BoxShadow {
                    color: hsla_from_rgb_alpha(OLED_SEG_SUCCESS, orb_alpha * 0.85),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(12.0),
                    spread_radius: px(3.0),
                    inset: false,
                }];
                window.paint_drop_shadows(orb_bounds, Corners::all(px(orb_r)), &glow);
                window.paint_quad(quad(
                    orb_bounds,
                    px(orb_r),
                    hsla_from_rgb_alpha(OLED_SEG_SUCCESS, orb_alpha),
                    px(0.0),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            }
        }
    });
}

// ============================================================================
// 5. 主操作台画布：M2 双圈冲击环 + M3 声控 48 刻度光环与柔光 + M5 光环收回
// ============================================================================

#[derive(Clone, Copy)]
pub(crate) struct DeckHaloRenderState {
    pub bars: [f32; WAVEFORM_BARS],
    pub level: f32,
    pub is_recording: bool,
    pub reduce_motion: bool,
    pub ring1_t: Option<f32>,
    pub ring2_t: Option<f32>,
    pub ignition_t: Option<f32>,
    pub retract_t: Option<f32>,
}

/// 绘制录音键外围光环与冲击波（位于按键与待保存区底层，不占布局高度，不盖住按钮或文字）。
pub(crate) fn paint_deck_halo(
    bounds: Bounds<Pixels>,
    state: DeckHaloRenderState,
    window: &mut Window,
) {
    if state.reduce_motion {
        return;
    }
    let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
    let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;

    // 1. M3 声控光环 & M5 光环收回系数
    let on = if state.is_recording {
        match state.ignition_t {
            Some(ig) => ease_out_cubic((ig / 0.35).clamp(0.0, 1.0)),
            None => 1.0,
        }
    } else if let Some(rt) = state.retract_t {
        (1.0 - ease_out_cubic(rt)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    if on > 0.01 {
        let lvl = state.level.clamp(0.0, 1.0);

        // 1a. 外层橘红柔光（使用 BoxShadow blur + spread 模拟径向柔光；安静时极轻几乎静止）
        let glow_r = 32.0_f32;
        let glow_alpha = ((0.08 + 0.34 * lvl) * on).clamp(0.0, 0.52);
        let blur = 10.0 + lvl * 22.0 * on;
        let spread = 1.0 + lvl * 12.0 * on;
        let glow_bounds = Bounds::new(
            point(px(cx - glow_r), px(cy - glow_r)),
            size(px(glow_r * 2.0), px(glow_r * 2.0)),
        );
        let shadow = [BoxShadow {
            color: hsla_from_rgb_alpha(OLED_ACCENT, glow_alpha),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(blur),
            spread_radius: px(spread),
            inset: false,
        }];
        window.paint_drop_shadows(glow_bounds, Corners::all(px(glow_r)), &shadow);

        // 1b. 48 根放射刻度（按 4 档透明度合批绘制，最多 4 次 Path tessellation，大幅降低 CPU 开销）
        let mut buckets: [Option<PathBuilder>; 4] = [None, None, None, None];
        let bucket_alphas = [0.28_f32, 0.48_f32, 0.72_f32, 0.94_f32];
        let r_inner = 41.0_f32;

        for i in 0..48usize {
            let angle = (i as f32 / 48.0) * TAU - FRAC_PI_2;
            let bar_idx = WAVEFORM_BARS - 1 - (i as isize - 24).unsigned_abs() % 24;
            let v = state.bars[bar_idx].clamp(0.0, 1.0) * on;
            let tick_len = 1.0 + v * 11.0; // 1–12px
            let r_outer = r_inner + tick_len;

            let cos_a = angle.cos();
            let sin_a = angle.sin();
            let p0 = point(px(cx + cos_a * r_inner), px(cy + sin_a * r_inner));
            let p1 = point(px(cx + cos_a * r_outer), px(cy + sin_a * r_outer));

            let bucket_idx = if v < 0.15 {
                0
            } else if v < 0.40 {
                1
            } else if v < 0.70 {
                2
            } else {
                3
            };
            let builder = buckets[bucket_idx].get_or_insert_with(|| {
                PathBuilder::stroke(px(1.6)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: 1.6,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                }))
            });
            builder.move_to(p0);
            builder.line_to(p1);
        }

        for (idx, builder) in buckets.into_iter().enumerate() {
            if let Some(b) = builder
                && let Ok(path) = b.build()
            {
                let a = (bucket_alphas[idx] * on).clamp(0.0, 1.0);
                window.paint_path(path, hsla_from_rgb_alpha(OLED_ACCENT, a));
            }
        }
    }

    // 2. M2 两圈冲击环（间隔 110ms，半径 34 -> 78px，淡出）
    for ring_t in [state.ring1_t, state.ring2_t].into_iter().flatten() {
        let u = ring_t.clamp(0.0, 1.0);
        if u <= 0.0 || u >= 1.0 {
            continue;
        }
        let radius = 34.0 + ease_out_cubic(u) * 44.0;
        let line_w = 2.5 * (1.0 - u) + 0.5;
        let alpha = (1.0 - u) * 0.70;
        if let Some(path) = build_circle_stroke_path(cx, cy, radius, line_w, 48) {
            window.paint_path(path, hsla_from_rgb_alpha(OLED_ACCENT, alpha));
        }
    }
}

/// 构造闭合圆形描边路径（用于 M2 / M10 冲击环）。
pub(crate) fn build_circle_stroke_path(
    cx: f32,
    cy: f32,
    radius: f32,
    line_width: f32,
    segments: usize,
) -> Option<gpui::Path> {
    if radius <= 0.5 || segments < 8 {
        return None;
    }
    let mut builder = PathBuilder::stroke(px(line_width)).with_style(PathStyle::Stroke(
        StrokeOptions {
            line_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        },
    ));
    for i in 0..=segments {
        let a = (i as f32 / segments as f32) * TAU;
        let pt = point(px(cx + a.cos() * radius), px(cy + a.sin() * radius));
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.close();
    builder.build().ok()
}

/// M5 保存回执渐进描绘对勾（匹配 ICON_CHECK 16x16 坐标系）。
pub(crate) fn paint_animated_checkmark(
    bounds: Bounds<Pixels>,
    progress: f32,
    color_hex: u32,
    window: &mut Window,
) {
    let t = progress.clamp(0.0, 1.0);
    if t <= 0.005 {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    // ICON_CHECK: M 3.2 8.4 L 6.4 11.6 L 12.8 4.6 (in 16x16 viewBox)
    let p0 = (3.2_f32, 8.4_f32);
    let p1 = (6.4_f32, 11.6_f32);
    let p2 = (12.8_f32, 4.6_f32);

    let len1 = ((p1.0 - p0.0).powi(2) + (p1.1 - p0.1).powi(2)).sqrt();
    let len2 = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2)).sqrt();
    let total = len1 + len2;
    let target = t * total;

    let map_pt = |(x, y): (f32, f32)| point(px(ox + (x / 16.0) * w), px(oy + (y / 16.0) * h));

    let mut builder = PathBuilder::stroke(px(1.6)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: 1.6,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }));
    builder.move_to(map_pt(p0));

    if target <= len1 {
        let u = target / len1;
        let cur = (p0.0 + (p1.0 - p0.0) * u, p0.1 + (p1.1 - p0.1) * u);
        builder.line_to(map_pt(cur));
    } else {
        builder.line_to(map_pt(p1));
        let u = ((target - len1) / len2).clamp(0.0, 1.0);
        let cur = (p1.0 + (p2.0 - p1.0) * u, p1.1 + (p2.1 - p1.1) * u);
        builder.line_to(map_pt(cur));
    }

    if let Ok(path) = builder.build() {
        window.paint_path(path, rgb(color_hex));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fx_timeline_lifecycle_and_reduce_motion() {
        let t0 = Instant::now();
        let mut tl = FxEventTimeline::default();
        assert!(!tl.is_any_active(t0));

        // 减少动态效果：触发后不激活任何时间轴
        tl.trigger(FxEventKind::Boot, t0, true);
        assert!(!tl.is_any_active(t0));
        assert_eq!(tl.progress(FxEventKind::Boot, t0, DURATION_BOOT_MS), None);

        // 正常触发 Boot（900ms）
        tl.trigger(FxEventKind::Boot, t0, false);
        assert!(tl.is_any_active(t0));
        assert!(tl.progress(FxEventKind::Boot, t0 + Duration::from_millis(450), DURATION_BOOT_MS).is_some());
        assert!(!tl.is_any_active(t0 + Duration::from_millis(DURATION_BOOT_MS + 1)));

        // Ignition 含双环（0ms 与 +110ms 延迟，单环 520ms -> 总长 630ms）
        tl.trigger(FxEventKind::Ignition, t0, false);
        assert!(tl.progress(FxEventKind::Ignition, t0 + Duration::from_millis(50), DURATION_IGNITION_RING_MS).is_some());
        assert!(tl.progress_delayed(FxEventKind::Ignition, t0 + Duration::from_millis(50), DURATION_IGNITION_RING_DELAY_MS, DURATION_IGNITION_RING_MS).is_none());
        assert!(tl.progress_delayed(FxEventKind::Ignition, t0 + Duration::from_millis(200), DURATION_IGNITION_RING_DELAY_MS, DURATION_IGNITION_RING_MS).is_some());
        assert!(tl.is_any_active(t0 + Duration::from_millis(600)));
        assert!(!tl.is_any_active(t0 + Duration::from_millis(640)));

        // Save 结束后 prune_expired 报告 save_ended=true 且不再活跃
        tl.trigger(FxEventKind::Save, t0, false);
        assert_eq!(tl.prune_expired(t0 + Duration::from_millis(300)), (false, false));
        assert!(tl.is_any_active(t0 + Duration::from_millis(300)));
        assert_eq!(
            tl.prune_expired(t0 + Duration::from_millis(DURATION_SAVE_CONVERGE_MS + 10)),
            (true, false)
        );
        assert!(!tl.is_any_active(t0 + Duration::from_millis(DURATION_SAVE_CONVERGE_MS + 10)));
    }

    #[test]
    fn test_spark_system_cap_and_decay_and_reduce_motion() {
        let mut sys = SparkSystem::with_seed(42);
        assert!(!sys.is_active());

        // reduce_motion 下不生成任何粒子
        assert_eq!(sys.try_spawn_transient(0.95, 0.1, 300.0, 26.0, true), 0);
        assert_eq!(sys.len(), 0);

        // 连续强瞬态生成粒子，严格不超过 MAX_SPARKS (24)
        for _ in 0..20 {
            sys.try_spawn_transient(0.92, 0.15, 300.0, 26.0, false);
        }
        assert_eq!(sys.len(), MAX_SPARKS);
        assert!(sys.is_active());

        // 推进时间超过最大寿命后粒子全部消亡
        for _ in 0..10 {
            sys.step(0.08);
        }
        assert_eq!(sys.len(), 0);
        assert!(!sys.is_active());
    }

    #[test]
    fn test_waveform_fx_subpixel_scroll_and_afterglow() {
        let mut wf = WaveformFxState::default();
        wf.reset_for_new_recording();

        let mut snap = vec![0.0; WAVEFORM_BARS];
        snap[WAVEFORM_BARS - 1] = 0.85;

        // 首帧到达
        wf.sync_recording(&snap, WAVEFORM_FRAMES_PER_BAR, 0.016, false);
        assert_eq!(wf.scroll_phase(), 0.0);
        assert!((wf.ghost()[WAVEFORM_BARS - 1] - 0.85).abs() < 0.05);

        // 16ms 后尚未到达新柱，scroll_phase 平滑前进约 0.4
        wf.sync_recording(&snap, WAVEFORM_FRAMES_PER_BAR, 0.016, false);
        assert!(wf.scroll_phase() > 0.35 && wf.scroll_phase() < 0.45);

        // 再过 24ms 到达下一根柱（frames_written 步进 1920），scroll_phase 连续回绕不跳变，残影随柱左移
        let mut snap2 = vec![0.0; WAVEFORM_BARS];
        snap2[WAVEFORM_BARS - 2] = 0.85;
        snap2[WAVEFORM_BARS - 1] = 0.10;
        let (arrived, _, _) = wf.sync_recording(&snap2, WAVEFORM_FRAMES_PER_BAR * 2, 0.024, false);
        assert!(arrived);
        assert!(wf.scroll_phase() < 0.1);
        // 新柱值为 0.10，旧峰左移到 WAVEFORM_BARS - 2
        assert!(wf.ghost()[WAVEFORM_BARS - 2] >= 0.80);

        // reduce_motion 下锁死 scroll_phase=1.0 且不留残影
        wf.sync_recording(&snap2, WAVEFORM_FRAMES_PER_BAR * 3, 0.016, true);
        assert_eq!(wf.scroll_phase(), 1.0);
        assert_eq!(wf.ghost(), wf.bars());
    }

    #[test]
    fn test_should_request_fx_frame_stops_when_settled_or_hidden() {
        // 隐藏到托盘或最小化：永不请求帧
        assert!(!should_request_fx_frame(false, true, false, true, true, true, true, true, true));
        // 待机全部收敛：零动画帧
        assert!(!should_request_fx_frame(true, false, false, false, false, false, false, false, false));
        // 录音中正常模式：请求帧；reduce_motion 下不额外请求装饰帧
        assert!(should_request_fx_frame(true, true, false, false, false, false, false, false, false));
        assert!(!should_request_fx_frame(true, true, true, false, false, false, false, false, false));
        // 时间轴活跃时请求帧，结束后停止
        assert!(should_request_fx_frame(true, false, false, true, false, false, false, false, false));
        assert!(!should_request_fx_frame(true, false, true, true, true, true, true, false, true));
    }
}
