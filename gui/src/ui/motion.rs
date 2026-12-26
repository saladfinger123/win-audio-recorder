use crate::audio::WAVEFORM_BARS;
use gpui::{Animation, SpringConfig, pulsating_between};
use std::time::Duration;

// ============================================================================
// Motion Design System Tokens（统一时长、缓动与阻尼弹簧参数）
// ============================================================================

pub(crate) const DURATION_STATE_MS: u64 = 150;
pub(crate) const DURATION_PANEL_MS: u64 = 200;
pub(crate) const DURATION_THEME_MS: u64 = 420;
pub(crate) const DURATION_TOAST_IN_MS: u64 = 190;
pub(crate) const DURATION_SAVED_FEEDBACK_MS: u64 = 680;
pub(crate) const DURATION_REC_PULSE_MS: u64 = 1400;

// P0 动效时长与物理常量（M1–M5）
pub(crate) const DURATION_BOOT_MS: u64 = 900;
pub(crate) const DURATION_IGNITION_RING_MS: u64 = 520;
pub(crate) const DURATION_IGNITION_RING_DELAY_MS: u64 = 110;
pub(crate) const DURATION_IGNITION_WAVE_MS: u64 = 420;
pub(crate) const DURATION_FREEZE_MS: u64 = 520;
pub(crate) const DURATION_HALO_RETRACT_MS: u64 = 240;
pub(crate) const DURATION_SAVE_CONVERGE_MS: u64 = 620;
pub(crate) const DURATION_DISCARD_FADE_MS: u64 = 260;

// P1 动效时长与物理常量（M6–M10）
pub(crate) const DURATION_DIGIT_ROLL_MS: u64 = 180;
pub(crate) const DURATION_CHEVRON_MS: u64 = 180;
pub(crate) const DURATION_ROUTING_STAGGER_MS: u64 = 30;
pub(crate) const DURATION_ROUTING_TOTAL_MAX_MS: u64 = 260;
pub(crate) const DURATION_COMPACT_FLASH_MS: u64 = 380;
pub(crate) const DURATION_REMINDER_SLIDE_MS: u64 = 260;
pub(crate) const DURATION_REMINDER_BORDER_MS: u64 = 680;
pub(crate) const DURATION_REMINDER_RIPPLE_MS: u64 = 460;

/// 主窗口 / 迷你条动画帧的最小间隔：对齐垂直同步后 60Hz、120Hz 屏均为 60fps（144Hz 为 72fps，75Hz 为 75fps）。
pub(crate) const FX_MIN_FRAME_GAP_MICROS: u64 = 12_500;
/// 提醒卡片短时动效的定时器帧周期（17ms ≈ 58.8fps）。
pub(crate) const FX_FRAME_INTERVAL_MS: u64 = 17;
/// M4 峰值残影衰减速率（约 0.9 / 秒）。
pub(crate) const AFTERGLOW_DECAY_PER_SEC: f32 = 0.9;
/// audio.rs 每 40ms 推入一根新波形柱（2 × 960 帧 @ 48kHz）。
pub(crate) const WAVEFORM_BAR_INTERVAL_SECS: f32 = 0.04;
pub(crate) const WAVEFORM_FRAMES_PER_BAR: u64 = 1920;

/// 硬件按键按压与回弹弹簧（接近临界阻尼，有实体回弹感但无明显过冲）。
pub(crate) fn spring_tactile() -> SpringConfig {
    SpringConfig::new(620.0, 44.0, 1.0)
}

/// 录音圆点 ↔ 停止圆角方块形变弹簧（约 170ms 干脆收敛）。
pub(crate) fn spring_morph() -> SpringConfig {
    SpringConfig::new(520.0, 42.0, 1.0)
}

/// 硬件拨动开关弹簧。
pub(crate) fn spring_toggle() -> SpringConfig {
    SpringConfig::new(560.0, 40.0, 1.0)
}

/// 分段选择器背景滑块弹簧。
pub(crate) fn spring_segment() -> SpringConfig {
    SpringConfig::new(540.0, 42.0, 1.0)
}

/// 进入动效：Ease-Out Cubic（快进轻停）。
pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// 状态切换动效：Ease-In-Out Cubic。
pub(crate) fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// 加速落入动效：Ease-In Quad。
pub(crate) fn ease_in_quad(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t
}

/// 轻微弹性弹入：Ease-Out Back（用于回执卡片轻弹入场）。
pub(crate) fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 1.35_f32;
    let c3 = c1 + 1.0;
    let u = t - 1.0;
    1.0 + c3 * u * u * u + c1 * u * u
}

/// REC 呼吸灯（1400ms 低频克制亮度微脉动，自动遵守 `App::reduce_motion`）。
pub(crate) fn recording_pulse_animation() -> Animation {
    Animation::new(Duration::from_millis(DURATION_REC_PULSE_MS))
        .repeat_synced()
        .with_easing(pulsating_between(0.40, 1.0))
        .with_max_fps(20.0)
}

/// 元素原位淡入 / 面板展开一次性动效。
pub(crate) fn enter_animation(duration_ms: u64) -> Animation {
    Animation::new(Duration::from_millis(duration_ms))
        .with_easing(ease_out_cubic)
        .with_max_fps(60.0)
}

// ============================================================================
// 音频电平表弹道模型（快起 25ms、慢落、650ms 峰值保持、停录自然回落）
// ============================================================================

const METER_ATTACK_TAU_SECS: f32 = 0.025;
const METER_RELEASE_PER_SEC: f32 = 2.2;
const METER_PEAK_HOLD_SECS: f32 = 0.65;
const METER_PEAK_FALL_PER_SEC: f32 = 1.1;
const METER_SETTLE_EPSILON: f32 = 0.002;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MeterBallistics {
    pub display: f32,
    pub peak: f32,
    peak_hold_secs: f32,
}

impl MeterBallistics {
    pub(crate) fn reset(&mut self) {
        self.display = 0.0;
        self.peak = 0.0;
        self.peak_hold_secs = 0.0;
    }

    pub(crate) fn is_settled(&self) -> bool {
        self.display <= METER_SETTLE_EPSILON && self.peak <= METER_SETTLE_EPSILON
    }

    pub(crate) fn update(&mut self, target: f32, dt_secs: f32) {
        let target = target.clamp(0.0, 1.0);
        let dt = dt_secs.clamp(0.0, 0.15);

        if target >= self.display {
            let alpha = if dt <= 0.0 {
                0.0
            } else {
                1.0 - (-dt / METER_ATTACK_TAU_SECS).exp()
            };
            self.display += (target - self.display) * alpha;
            if (target - self.display).abs() < 0.005 {
                self.display = target;
            }
        } else {
            self.display = (self.display - METER_RELEASE_PER_SEC * dt).max(target);
        }

        if self.display >= self.peak {
            self.peak = self.display;
            self.peak_hold_secs = METER_PEAK_HOLD_SECS;
        } else if self.peak_hold_secs > 0.0 {
            self.peak_hold_secs = (self.peak_hold_secs - dt).max(0.0);
        } else {
            self.peak = (self.peak - METER_PEAK_FALL_PER_SEC * dt).max(self.display);
        }
    }
}

// ============================================================================
// 波形基于时间的轻微插值器（保留真实瞬态 + 停录冻结 + 保存后平滑归位）
// ============================================================================

#[allow(dead_code)]
const WAVE_ATTACK_TAU_SECS: f32 = 0.018;
#[allow(dead_code)]
const WAVE_RELEASE_TAU_SECS: f32 = 0.075;
#[allow(dead_code)]
const WAVE_IDLE_DECAY_TAU_SECS: f32 = 0.11;
#[allow(dead_code)]
const WAVE_SETTLE_EPSILON: f32 = 0.004;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct WaveformSmoother {
    display: Vec<f32>,
}

impl Default for WaveformSmoother {
    fn default() -> Self {
        Self {
            display: vec![0.0; WAVEFORM_BARS],
        }
    }
}

#[allow(dead_code)]
impl WaveformSmoother {
    pub(crate) fn values(&self) -> &[f32] {
        &self.display
    }

    pub(crate) fn is_settled(&self) -> bool {
        self.display.iter().all(|&v| v <= WAVE_SETTLE_EPSILON)
    }

    /// 录音中：保留真实瞬态的同时抑制 25Hz/30Hz 节拍差导致的柱高突变。
    pub(crate) fn update_live(&mut self, target: &[f32], dt_secs: f32, reduce_motion: bool) {
        self.ensure_len(target.len());
        if reduce_motion {
            for (d, &t) in self.display.iter_mut().zip(target.iter()) {
                *d = t.clamp(0.0, 1.0);
            }
            return;
        }
        let dt = dt_secs.clamp(0.0, 0.15);
        let attack = 1.0 - (-dt / WAVE_ATTACK_TAU_SECS).exp();
        let release = 1.0 - (-dt / WAVE_RELEASE_TAU_SECS).exp();
        for (d, &raw) in self.display.iter_mut().zip(target.iter()) {
            let t = raw.clamp(0.0, 1.0);
            let alpha = if t >= *d { attack } else { release };
            *d += (t - *d) * alpha;
            if (*d - t).abs() < 0.003 {
                *d = t;
            }
        }
    }

    /// 停录待保存态：冻结最后一帧有效波形，直到确认保存或丢弃。
    pub(crate) fn freeze(&mut self, snapshot: &[f32]) {
        if snapshot.is_empty() {
            return;
        }
        self.ensure_len(snapshot.len());
        for (d, &raw) in self.display.iter_mut().zip(snapshot.iter()) {
            *d = raw.clamp(0.0, 1.0);
        }
    }

    /// 保存完成或丢弃后：平滑回落到安静水平待机基线。
    pub(crate) fn decay_to_idle(&mut self, dt_secs: f32, reduce_motion: bool) {
        if reduce_motion {
            self.display.fill(0.0);
            return;
        }
        let dt = dt_secs.clamp(0.0, 0.15);
        let factor = (-dt / WAVE_IDLE_DECAY_TAU_SECS).exp();
        for d in &mut self.display {
            *d *= factor;
            if *d <= WAVE_SETTLE_EPSILON {
                *d = 0.0;
            }
        }
    }

    fn ensure_len(&mut self, len: usize) {
        let len = len.max(1);
        if self.display.len() != len {
            self.display.resize(len, 0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_meter_ballistics_fast_attack_slow_release_and_peak_hold() {
        let mut m = MeterBallistics::default();
        assert!(m.is_settled());

        // 快起：50ms 内应快速逼近峰值并锁住 peak
        m.update(0.9, 0.05);
        assert!(m.display > 0.75);
        assert!((m.peak - m.display).abs() < 1e-5);
        assert!(!m.is_settled());

        let held_peak = m.peak;
        // 信号瞬间回落 0.0，100ms 后显示值缓慢下降，但 peak 处于 650ms 保持期内不动
        m.update(0.0, 0.1);
        assert!(m.display < held_peak && m.display > 0.4);
        assert!((m.peak - held_peak).abs() < 1e-5);

        // 超过保持期后 peak 开始自然回落并最终归零收敛
        for _ in 0..25 {
            m.update(0.0, 0.1);
        }
        assert!(m.is_settled());

        m.reset();
        assert_eq!(m.display, 0.0);
        assert_eq!(m.peak, 0.0);
    }

    #[test]
    fn test_waveform_smoother_live_freeze_and_idle_decay() {
        let mut wf = WaveformSmoother::default();
        assert!(wf.is_settled());

        let mut frame = vec![0.0; WAVEFORM_BARS];
        frame[WAVEFORM_BARS - 1] = 0.85;
        wf.update_live(&frame, 0.033, false);
        assert!(wf.values()[WAVEFORM_BARS - 1] > 0.65);

        // 冻结保存最后有效波形
        wf.freeze(&frame);
        assert!((wf.values()[WAVEFORM_BARS - 1] - 0.85).abs() < 1e-5);

        // 回到待机态平滑衰减直至收敛
        for _ in 0..12 {
            wf.decay_to_idle(0.08, false);
        }
        assert!(wf.is_settled());
    }

    #[test]
    fn test_easing_bounds() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!(ease_out_cubic(0.5) > 0.8);
        assert_eq!(ease_in_out_cubic(0.0), 0.0);
        assert_eq!(ease_in_out_cubic(0.5), 0.5);
        assert_eq!(ease_in_out_cubic(1.0), 1.0);
    }
}
