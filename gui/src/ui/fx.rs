use crate::audio::WAVEFORM_BARS;
use crate::ui::motion::{
    AFTERGLOW_DECAY_PER_SEC, DURATION_BOOT_MS, DURATION_CHEVRON_MS, DURATION_DIGIT_ROLL_MS,
    DURATION_DISCARD_FADE_MS, DURATION_FREEZE_MS, DURATION_HALO_RETRACT_MS,
    DURATION_IGNITION_RING_DELAY_MS, DURATION_IGNITION_RING_MS, DURATION_ROUTING_STAGGER_MS,
    DURATION_ROUTING_TOTAL_MAX_MS, DURATION_SAVE_CONVERGE_MS, DURATION_THEME_MS,
    FX_MIN_FRAME_GAP_MICROS,
    WAVEFORM_BAR_INTERVAL_SECS, WAVEFORM_FRAMES_PER_BAR, ease_in_out_cubic, ease_in_quad,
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

/// 距上次绘制是否已满最小帧间隔（由垂直同步回调调用）。
pub(crate) fn fx_frame_due(last_render_at: Option<Instant>, now: Instant) -> bool {
    last_render_at.is_none_or(|at| {
        now.saturating_duration_since(at) >= Duration::from_micros(FX_MIN_FRAME_GAP_MICROS)
    })
}

/// 已排队的动画帧能否代替一次普通刷新；若动画帧停滞（超过 100ms 未绘制）则仍走普通刷新兜底。
pub(crate) fn fx_frame_covers_notify(
    frame_pending: bool,
    last_render_at: Option<Instant>,
    now: Instant,
) -> bool {
    frame_pending
        && last_render_at
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(100))
}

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
    ThemeSweep,
    RoutingExpand,
    RoutingChevron,
    OutputPicker,
    OutputChevron,
    InputPicker,
    InputChevron,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct FxEventTimeline {
    boot: Option<Instant>,
    ignition: Option<Instant>,
    freeze: Option<Instant>,
    save: Option<Instant>,
    discard: Option<Instant>,
    theme_sweep: Option<Instant>,
    routing_expand: Option<Instant>,
    routing_chevron: Option<Instant>,
    output_picker: Option<Instant>,
    output_chevron: Option<Instant>,
    input_picker: Option<Instant>,
    input_chevron: Option<Instant>,
}

impl FxEventTimeline {
    pub(crate) fn trigger(&mut self, kind: FxEventKind, now: Instant, reduce_motion: bool) {
        if reduce_motion {
            // 减少动态效果模式下不武装任何装饰事件，保持终态且零帧刷新
            match kind {
                FxEventKind::Boot => self.boot = None,
                FxEventKind::Ignition
                | FxEventKind::Freeze
                | FxEventKind::Save
                | FxEventKind::Discard => {
                    self.ignition = None;
                    self.freeze = None;
                    self.save = None;
                    self.discard = None;
                }
                FxEventKind::ThemeSweep => self.theme_sweep = None,
                FxEventKind::RoutingExpand => self.routing_expand = None,
                FxEventKind::RoutingChevron => self.routing_chevron = None,
                FxEventKind::OutputPicker => self.output_picker = None,
                FxEventKind::OutputChevron => self.output_chevron = None,
                FxEventKind::InputPicker => self.input_picker = None,
                FxEventKind::InputChevron => self.input_chevron = None,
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
            FxEventKind::ThemeSweep => {
                self.theme_sweep = Some(now);
            }
            FxEventKind::RoutingExpand => {
                self.routing_expand = Some(now);
            }
            FxEventKind::RoutingChevron => {
                self.routing_chevron = Some(now);
            }
            FxEventKind::OutputPicker => {
                self.output_picker = Some(now);
            }
            FxEventKind::OutputChevron => {
                self.output_chevron = Some(now);
            }
            FxEventKind::InputPicker => {
                self.input_picker = Some(now);
            }
            FxEventKind::InputChevron => {
                self.input_chevron = Some(now);
            }
        }
    }

    pub(crate) fn clear_all(&mut self) {
        self.boot = None;
        self.ignition = None;
        self.freeze = None;
        self.save = None;
        self.discard = None;
        self.theme_sweep = None;
        self.routing_expand = None;
        self.routing_chevron = None;
        self.output_picker = None;
        self.output_chevron = None;
        self.input_picker = None;
        self.input_chevron = None;
    }

    fn slot(&self, kind: FxEventKind) -> Option<Instant> {
        match kind {
            FxEventKind::Boot => self.boot,
            FxEventKind::Ignition => self.ignition,
            FxEventKind::Freeze => self.freeze,
            FxEventKind::Save => self.save,
            FxEventKind::Discard => self.discard,
            FxEventKind::ThemeSweep => self.theme_sweep,
            FxEventKind::RoutingExpand => self.routing_expand,
            FxEventKind::RoutingChevron => self.routing_chevron,
            FxEventKind::OutputPicker => self.output_picker,
            FxEventKind::OutputChevron => self.output_chevron,
            FxEventKind::InputPicker => self.input_picker,
            FxEventKind::InputChevron => self.input_chevron,
        }
    }

    fn total_duration_ms(kind: FxEventKind) -> u64 {
        match kind {
            FxEventKind::Boot => DURATION_BOOT_MS,
            FxEventKind::Ignition => DURATION_IGNITION_RING_DELAY_MS + DURATION_IGNITION_RING_MS,
            FxEventKind::Freeze => DURATION_FREEZE_MS.max(DURATION_HALO_RETRACT_MS),
            FxEventKind::Save => DURATION_SAVE_CONVERGE_MS,
            FxEventKind::Discard => DURATION_DISCARD_FADE_MS,
            FxEventKind::ThemeSweep => DURATION_THEME_MS,
            FxEventKind::RoutingExpand | FxEventKind::OutputPicker | FxEventKind::InputPicker => {
                DURATION_ROUTING_TOTAL_MAX_MS
            }
            FxEventKind::RoutingChevron
            | FxEventKind::OutputChevron
            | FxEventKind::InputChevron => DURATION_CHEVRON_MS,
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
        if self
            .theme_sweep
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::ThemeSweep)))
        {
            self.theme_sweep = None;
        }
        if self
            .routing_expand
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::RoutingExpand)))
        {
            self.routing_expand = None;
        }
        if self
            .routing_chevron
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::RoutingChevron)))
        {
            self.routing_chevron = None;
        }
        if self
            .output_picker
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::OutputPicker)))
        {
            self.output_picker = None;
        }
        if self
            .output_chevron
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::OutputChevron)))
        {
            self.output_chevron = None;
        }
        if self
            .input_picker
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::InputPicker)))
        {
            self.input_picker = None;
        }
        if self
            .input_chevron
            .is_some_and(|s| now.saturating_duration_since(s) >= Duration::from_millis(Self::total_duration_ms(FxEventKind::InputChevron)))
        {
            self.input_chevron = None;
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
            FxEventKind::ThemeSweep,
            FxEventKind::RoutingExpand,
            FxEventKind::RoutingChevron,
            FxEventKind::OutputPicker,
            FxEventKind::OutputChevron,
            FxEventKind::InputPicker,
            FxEventKind::InputChevron,
        ]
        .into_iter()
        .any(|k| self.progress(k, now, Self::total_duration_ms(k)).is_some())
    }

    /// 返回事件已流逝毫秒数（仅在 `[0, total_duration_ms)` 活跃窗口内返回 `Some`）。
    pub(crate) fn elapsed_ms(&self, kind: FxEventKind, now: Instant) -> Option<f32> {
        let start = self.slot(kind)?;
        let elapsed = now.saturating_duration_since(start).as_secs_f32() * 1000.0;
        let max_ms = Self::total_duration_ms(kind) as f32;
        if elapsed < max_ms {
            Some(elapsed)
        } else {
            None
        }
    }
}

// ============================================================================
// 1b. M6 时间码单数字滚动状态机（仅变化位向上滚动 180ms，未变位纹丝不动）
// ============================================================================

const MAX_TIMECODE_DIGITS: usize = 10;

#[derive(Debug, Clone, Copy)]
struct DigitSlot {
    current: char,
    previous: char,
    changed_at: Option<Instant>,
}

impl Default for DigitSlot {
    fn default() -> Self {
        Self {
            current: '0',
            previous: '0',
            changed_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DigitSlotView {
    pub prev: char,
    pub curr: char,
    /// `Some(0.0..1.0)` 表示该位正在滚动，`None` 表示静止。
    pub roll_t: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DigitRollSnapshot {
    pub slots: [DigitSlotView; MAX_TIMECODE_DIGITS],
    pub hh_len: usize,
    pub total_len: usize,
}

impl DigitRollSnapshot {
    pub(crate) fn hh(&self) -> &[DigitSlotView] {
        &self.slots[..self.hh_len]
    }

    pub(crate) fn mm(&self) -> &[DigitSlotView] {
        &self.slots[self.hh_len..self.hh_len + 2]
    }

    pub(crate) fn ss(&self) -> &[DigitSlotView] {
        &self.slots[self.hh_len + 2..self.total_len]
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DigitRoller {
    slots: [DigitSlot; MAX_TIMECODE_DIGITS],
    hh_len: usize,
    total_len: usize,
    initialized: bool,
}

impl Default for DigitRoller {
    fn default() -> Self {
        Self {
            slots: [DigitSlot::default(); MAX_TIMECODE_DIGITS],
            hh_len: 2,
            total_len: 6,
            initialized: false,
        }
    }
}

impl DigitRoller {
    /// 喂入最新 `(hh, mm, ss)` 读数，仅对发生数值变化的位启动 180ms 滚动。
    pub(crate) fn update(
        &mut self,
        hh: &str,
        mm: &str,
        ss: &str,
        now: Instant,
        reduce_motion: bool,
    ) {
        let mut buf = ['0'; MAX_TIMECODE_DIGITS];
        let mut len = 0usize;
        let hh_len = hh.chars().count().min(MAX_TIMECODE_DIGITS - 4);
        for ch in hh.chars().take(hh_len).chain(mm.chars().take(2)).chain(ss.chars().take(2)) {
            if len < MAX_TIMECODE_DIGITS {
                buf[len] = ch;
                len += 1;
            }
        }
        if len < 6 {
            return;
        }

        if !self.initialized || self.total_len != len || self.hh_len != hh_len {
            self.hh_len = hh_len;
            self.total_len = len;
            for i in 0..len {
                self.slots[i] = DigitSlot {
                    current: buf[i],
                    previous: buf[i],
                    changed_at: None,
                };
            }
            self.initialized = true;
            return;
        }

        let dur = Duration::from_millis(DURATION_DIGIT_ROLL_MS);
        for i in 0..len {
            let slot = &mut self.slots[i];
            if buf[i] != slot.current {
                slot.previous = slot.current;
                slot.current = buf[i];
                slot.changed_at = if reduce_motion { None } else { Some(now) };
            } else if slot
                .changed_at
                .is_some_and(|at| reduce_motion || now.saturating_duration_since(at) >= dur)
            {
                slot.changed_at = None;
            }
        }
    }

    pub(crate) fn prune_expired(&mut self, now: Instant) {
        let dur = Duration::from_millis(DURATION_DIGIT_ROLL_MS);
        for slot in &mut self.slots[..self.total_len] {
            if slot
                .changed_at
                .is_some_and(|at| now.saturating_duration_since(at) >= dur)
            {
                slot.changed_at = None;
            }
        }
    }

    pub(crate) fn is_active(&self, now: Instant) -> bool {
        let dur = Duration::from_millis(DURATION_DIGIT_ROLL_MS);
        self.slots[..self.total_len].iter().any(|s| {
            s.changed_at
                .is_some_and(|at| now.saturating_duration_since(at) < dur)
        })
    }

    pub(crate) fn snapshot(&self, now: Instant) -> DigitRollSnapshot {
        let dur_secs = DURATION_DIGIT_ROLL_MS as f32 / 1000.0;
        let mut views = [DigitSlotView {
            prev: '0',
            curr: '0',
            roll_t: None,
        }; MAX_TIMECODE_DIGITS];
        for i in 0..self.total_len {
            let s = self.slots[i];
            let roll_t = s.changed_at.and_then(|at| {
                let elapsed = now.saturating_duration_since(at).as_secs_f32();
                if elapsed < dur_secs {
                    Some((elapsed / dur_secs).clamp(0.0, 1.0))
                } else {
                    None
                }
            });
            views[i] = DigitSlotView {
                prev: s.previous,
                curr: s.current,
                roll_t,
            };
        }
        DigitRollSnapshot {
            slots: views,
            hh_len: self.hh_len,
            total_len: self.total_len,
        }
    }
}

/// M8 列表行错峰入场计算：间隔 30ms（行数过多时自动压缩步长），总长严格不超过 260ms。
/// 返回 `(opacity, y_offset_px)`，其中 `y_offset_px` 从 `6.0 -> 0.0`（用于 `Position::Relative` 的 `top`，绝不改变布局高度）。
pub(crate) fn stagger_row_motion(
    elapsed_ms: Option<f32>,
    row_idx: usize,
    total_rows: usize,
    reduce_motion: bool,
) -> (f32, f32) {
    if reduce_motion {
        return (1.0, 0.0);
    }
    let Some(elapsed) = elapsed_ms else {
        return (1.0, 0.0);
    };
    let row_dur = 140.0_f32;
    let max_stagger_span = (DURATION_ROUTING_TOTAL_MAX_MS as f32 - row_dur).max(0.0);
    let step = if total_rows <= 1 {
        0.0
    } else {
        (max_stagger_span / (total_rows - 1) as f32).min(DURATION_ROUTING_STAGGER_MS as f32)
    };
    let delay = (row_idx as f32 * step).min(max_stagger_span);
    let local = ((elapsed - delay) / row_dur).clamp(0.0, 1.0);
    let eased = ease_out_cubic(local);
    (eased, (1.0 - eased) * 6.0)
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

    #[cfg(test)]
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

// ============================================================================
// 6. P1 Canvas 绘制：M7 机身淡橘光带横扫 / M9 迷你条底边声控光带与状态闪过 / M10 提醒卡片描边走光与冲击环
// ============================================================================

/// M7 主题切换：一道 96px 宽的淡橘光带在 420ms 内横扫整个机身（克制低透明，无整窗闪烁）。
pub(crate) fn paint_theme_sweep(bounds: Bounds<Pixels>, progress: f32, window: &mut Window) {
    let u = ease_in_out_cubic(progress.clamp(0.0, 1.0));
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    let band_w = 96.0_f32;
    let half_w = band_w * 0.5;
    let band_left = ox - band_w + (w + band_w * 2.0) * u;
    let peak_alpha = 0.22_f32 * (1.0 - (u - 0.5).abs() * 0.4);

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 左半段：透明 -> 淡橘
        window.paint_quad(quad(
            Bounds::new(point(px(band_left), px(oy)), size(px(half_w + 0.5), px(h))),
            px(0.0),
            linear_gradient(
                90.0,
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, 0.0), 0.0),
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, peak_alpha), 1.0),
            ),
            px(0.0),
            gpui::transparent_black(),
            Default::default(),
        ));
        // 右半段：淡橘 -> 透明
        window.paint_quad(quad(
            Bounds::new(point(px(band_left + half_w), px(oy)), size(px(half_w), px(h))),
            px(0.0),
            linear_gradient(
                90.0,
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, peak_alpha), 0.0),
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, 0.0), 1.0),
            ),
            px(0.0),
            gpui::transparent_black(),
            Default::default(),
        ));
    });
}

/// M9 迷你条底边 2px 光带：录音中宽度与亮度随电平变化；开始/停录/保存时各闪过一次对应颜色。
pub(crate) fn paint_compact_bottom_ribbon(
    bounds: Bounds<Pixels>,
    is_recording: bool,
    level: f32,
    flash: Option<(u32, f32)>,
    reduce_motion: bool,
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 2.0 || h <= 0.5 {
        return;
    }
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    if reduce_motion {
        // 减少动态效果：录音时仅保留静态 2px 橘红细线，无呼吸/闪烁
        if is_recording {
            window.paint_quad(quad(
                bounds,
                px(0.0),
                hsla_from_rgb_alpha(OLED_ACCENT, 0.55),
                px(0.0),
                gpui::transparent_black(),
                Default::default(),
            ));
        }
        return;
    }

    // 1. 录音中实时声控 2px 居中光带
    if is_recording {
        let lvl = level.clamp(0.0, 1.0);
        let ribbon_w = w * (0.16 + 0.84 * lvl);
        let half_w = ribbon_w * 0.5;
        let left = ox + (w - ribbon_w) * 0.5;
        let alpha = 0.24 + 0.76 * lvl;

        window.paint_quad(quad(
            Bounds::new(point(px(left), px(oy)), size(px(half_w + 0.5), px(h))),
            px(0.0),
            linear_gradient(
                90.0,
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, 0.0), 0.0),
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, alpha), 1.0),
            ),
            px(0.0),
            gpui::transparent_black(),
            Default::default(),
        ));
        window.paint_quad(quad(
            Bounds::new(point(px(left + half_w), px(oy)), size(px(half_w), px(h))),
            px(0.0),
            linear_gradient(
                90.0,
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, alpha), 0.0),
                linear_color_stop(hsla_from_rgb_alpha(OLED_ACCENT, 0.0), 1.0),
            ),
            px(0.0),
            gpui::transparent_black(),
            Default::default(),
        ));
    }

    // 2. 状态切换对应颜色闪过（开始橘红 / 停录琥珀 / 保存绿）
    if let Some((color_hex, t)) = flash {
        let u = t.clamp(0.0, 1.0);
        let expand = ease_out_cubic((u / 0.35).clamp(0.0, 1.0));
        let alpha = (1.0 - ease_in_quad(u)) * 0.95;
        let fw = w * expand;
        let left = ox + (w - fw) * 0.5;
        if fw > 1.0 && alpha > 0.01 {
            window.paint_quad(quad(
                Bounds::new(point(px(left), px(oy)), size(px(fw), px(h))),
                px(0.0),
                hsla_from_rgb_alpha(color_hex, alpha),
                px(0.0),
                gpui::transparent_black(),
                Default::default(),
            ));
        }
    }
}

/// 沿矩形四边按周长参数 `s ∈ [0, 1)` 采样坐标（顺时针：顶→右→底→左）。
fn rect_perimeter_point(ox: f32, oy: f32, w: f32, h: f32, s: f32) -> (f32, f32) {
    let perim = 2.0 * (w + h);
    let d = s.rem_euclid(1.0) * perim;
    if d <= w {
        (ox + d, oy)
    } else if d <= w + h {
        (ox + w, oy + (d - w))
    } else if d <= 2.0 * w + h {
        (ox + w - (d - w - h), oy + h)
    } else {
        (ox, oy + h - (d - 2.0 * w - h))
    }
}

/// M10 会议提醒卡片叠加画布：橘红光沿边框顺时针走一圈后停住 + 点「开始录制」时扩散一圈冲击环。
pub(crate) fn paint_reminder_overlay(
    bounds: Bounds<Pixels>,
    border_orbit_t: Option<f32>,
    ripple_t: Option<f32>,
    reduce_motion: bool,
    window: &mut Window,
) {
    if reduce_motion {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 4.0 || h <= 4.0 {
        return;
    }
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 1. 橘红光沿四边走一圈后平滑淡停
        if let Some(raw_t) = border_orbit_t {
            let t = raw_t.clamp(0.0, 1.0);
            let head = ease_in_out_cubic(t);
            let fade = if t > 0.82 {
                (1.0 - (t - 0.82) / 0.18).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let inset = 1.0_f32;
            let rx = ox + inset;
            let ry = oy + inset;
            let rw = (w - inset * 2.0).max(2.0);
            let rh = (h - inset * 2.0).max(2.0);
            let tail_len = 0.22_f32;
            let steps = 14usize;

            for i in 0..steps {
                let f0 = i as f32 / steps as f32;
                let f1 = (i + 1) as f32 / steps as f32;
                let s0 = head - tail_len * (1.0 - f0);
                let s1 = head - tail_len * (1.0 - f1);
                if s1 <= 0.0 {
                    continue;
                }
                let s0 = s0.max(0.0);
                let (x0, y0) = rect_perimeter_point(rx, ry, rw, rh, s0);
                let (x1, y1) = rect_perimeter_point(rx, ry, rw, rh, s1);

                // 若跨过拐角，补插入拐角点避免切角斜线
                let mut builder = PathBuilder::stroke(px(2.0)).with_style(PathStyle::Stroke(
                    StrokeOptions {
                        line_width: 2.0,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Default::default()
                    },
                ));
                builder.move_to(point(px(x0), px(y0)));
                // 检查中间是否跨越拐角
                let sm = (s0 + s1) * 0.5;
                let (xm, ym) = rect_perimeter_point(rx, ry, rw, rh, sm);
                builder.line_to(point(px(xm), px(ym)));
                builder.line_to(point(px(x1), px(y1)));
                if let Ok(path) = builder.build() {
                    let seg_alpha = (f1 * f1 * 0.92 * fade).clamp(0.0, 1.0);
                    window.paint_path(path, hsla_from_rgb_alpha(OLED_ACCENT, seg_alpha));
                }
            }

            // 头部亮斑
            let (hx, hy) = rect_perimeter_point(rx, ry, rw, rh, head);
            let head_r = 2.2_f32;
            let head_bounds = Bounds::new(
                point(px(hx - head_r), px(hy - head_r)),
                size(px(head_r * 2.0), px(head_r * 2.0)),
            );
            window.paint_quad(quad(
                head_bounds,
                px(head_r),
                hsla_from_rgb_alpha(0xFF8A4C, 0.95 * fade),
                px(0.0),
                gpui::transparent_black(),
                Default::default(),
            ));
        }

        // 2. 点击「开始录制」扩散一圈冲击环
        if let Some(raw_r) = ripple_t {
            let u = raw_r.clamp(0.0, 1.0);
            if u > 0.0 && u < 1.0 {
                let cx = ox + w * 0.36;
                let cy = oy + h - 32.0;
                let radius = 16.0 + ease_out_cubic(u) * 160.0;
                let line_w = 2.6 * (1.0 - u) + 0.6;
                let alpha = (1.0 - u) * 0.72;
                if let Some(path) = build_circle_stroke_path(cx, cy, radius, line_w, 48) {
                    window.paint_path(path, hsla_from_rgb_alpha(OLED_ACCENT, alpha));
                }
            }
        }
    });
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

    #[test]
    fn test_digit_roller_only_animates_changed_digits_and_respects_reduce_motion() {
        let t0 = Instant::now();
        let mut roller = DigitRoller::default();

        // 首次初始化不触发滚动
        roller.update("00", "00", "00", t0, false);
        assert!(!roller.is_active(t0));
        let snap0 = roller.snapshot(t0);
        assert!(snap0.ss().iter().all(|s| s.roll_t.is_none()));

        // 秒个位 0 -> 1：仅最后一位触发 180ms 滚动，其余 5 位静止
        let t1 = t0 + Duration::from_secs(1);
        roller.update("00", "00", "01", t1, false);
        assert!(roller.is_active(t1));
        let mid = t1 + Duration::from_millis(90);
        let snap1 = roller.snapshot(mid);
        assert!(snap1.hh().iter().all(|s| s.roll_t.is_none()));
        assert!(snap1.mm().iter().all(|s| s.roll_t.is_none()));
        assert!(snap1.ss()[0].roll_t.is_none());
        assert_eq!(snap1.ss()[1].prev, '0');
        assert_eq!(snap1.ss()[1].curr, '1');
        assert!(snap1.ss()[1].roll_t.is_some_and(|v| v > 0.45 && v < 0.55));

        // 180ms 后停止请求帧
        let done = t1 + Duration::from_millis(DURATION_DIGIT_ROLL_MS + 1);
        assert!(!roller.is_active(done));
        roller.prune_expired(done);
        assert!(roller.snapshot(done).ss()[1].roll_t.is_none());

        // 减少动态效果：变化位立即到位，不触发滚动
        let t2 = t1 + Duration::from_secs(1);
        roller.update("00", "00", "02", t2, true);
        assert!(!roller.is_active(t2));
        assert_eq!(roller.snapshot(t2).ss()[1].curr, '2');
        assert!(roller.snapshot(t2).ss()[1].roll_t.is_none());

        // 百小时（3 位小时）同样安全兼容
        roller.update("100", "00", "00", t2 + Duration::from_secs(1), false);
        assert_eq!(roller.snapshot(t2 + Duration::from_secs(1)).hh().len(), 3);
    }

    #[test]
    fn test_stagger_row_motion_respects_30ms_step_and_260ms_cap() {
        // 5 行路由区：间隔 30ms，第 4 行在 120ms 启动、260ms 结束
        let (op0, y0) = stagger_row_motion(Some(0.0), 0, 5, false);
        assert_eq!(op0, 0.0);
        assert!((y0 - 6.0).abs() < 1e-4);

        let (op4_early, _) = stagger_row_motion(Some(100.0), 4, 5, false);
        assert_eq!(op4_early, 0.0);

        let (op4_end, y4_end) = stagger_row_motion(Some(260.0), 4, 5, false);
        assert!((op4_end - 1.0).abs() < 1e-4);
        assert!(y4_end.abs() < 1e-4);

        // 12 行设备列表：自动压缩步长，末行在 260ms 仍完全结束
        let (op_last, y_last) = stagger_row_motion(Some(260.0), 11, 12, false);
        assert!((op_last - 1.0).abs() < 1e-4);
        assert!(y_last.abs() < 1e-4);

        // reduce_motion 下立即显示终态
        assert_eq!(stagger_row_motion(Some(10.0), 2, 5, true), (1.0, 0.0));
    }

    #[test]
    fn test_p1_timeline_events_and_reminder_perimeter_continuity() {
        let t0 = Instant::now();
        let mut tl = FxEventTimeline::default();

        // M7 主题横扫（420ms）与 M8 路由展开（260ms）/ 箭头（180ms）
        tl.trigger(FxEventKind::ThemeSweep, t0, false);
        tl.trigger(FxEventKind::RoutingExpand, t0, false);
        tl.trigger(FxEventKind::RoutingChevron, t0, false);
        assert!(tl.is_any_active(t0 + Duration::from_millis(100)));
        assert!(tl.elapsed_ms(FxEventKind::RoutingExpand, t0 + Duration::from_millis(130)).is_some());
        assert!(tl.progress(FxEventKind::RoutingChevron, t0 + Duration::from_millis(190), DURATION_CHEVRON_MS).is_none());
        assert!(tl.elapsed_ms(FxEventKind::RoutingExpand, t0 + Duration::from_millis(270)).is_none());
        assert!(tl.progress(FxEventKind::ThemeSweep, t0 + Duration::from_millis(350), DURATION_THEME_MS).is_some());
        assert!(!tl.is_any_active(t0 + Duration::from_millis(DURATION_THEME_MS + 1)));

        // reduce_motion 下全部不激活
        let mut tl_rm = FxEventTimeline::default();
        tl_rm.trigger(FxEventKind::ThemeSweep, t0, true);
        tl_rm.trigger(FxEventKind::RoutingExpand, t0, true);
        tl_rm.trigger(FxEventKind::OutputPicker, t0, true);
        assert!(!tl_rm.is_any_active(t0));

        // M10 矩形边框周长采样连续闭合
        let (x0, y0) = rect_perimeter_point(10.0, 20.0, 300.0, 100.0, 0.0);
        let (x1, y1) = rect_perimeter_point(10.0, 20.0, 300.0, 100.0, 1.0);
        assert!((x0 - 10.0).abs() < 1e-4 && (y0 - 20.0).abs() < 1e-4);
        assert!((x1 - 10.0).abs() < 1e-4 && (y1 - 20.0).abs() < 1e-4);
        let (xh, yh) = rect_perimeter_point(10.0, 20.0, 300.0, 100.0, 0.5);
        assert!((xh - 310.0).abs() < 1e-4 && (yh - 120.0).abs() < 1e-4);
    }

    #[test]
    fn test_fx_frame_pacing_caps_rate_and_falls_back_when_stalled() {
        let t0 = Instant::now();
        let at = |us: u64| t0 + Duration::from_micros(us);
        assert!(fx_frame_due(None, t0));
        // 120Hz：第一次垂直同步顺延，第二次绘制（60fps）；60Hz：每次绘制
        assert!(!fx_frame_due(Some(t0), at(8_333)));
        assert!(fx_frame_due(Some(t0), at(16_666)));

        assert!(fx_frame_covers_notify(true, Some(t0), at(33_000)));
        assert!(!fx_frame_covers_notify(false, Some(t0), at(33_000)));
        assert!(!fx_frame_covers_notify(true, None, t0));
        assert!(!fx_frame_covers_notify(true, Some(t0), at(100_000)));
    }
}
