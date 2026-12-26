use anyhow::{Context, Result, anyhow};
use hound::{SampleFormat, WavSpec, WavWriter};
use mp3lame_encoder::{Bitrate, Builder as Mp3Builder, FlushGap, Mode, MonoPcm, Quality};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wasapi::{AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

use crate::platform;

pub const CAPTURE_RATE: u32 = 48_000;
const MIX_CHUNK_FRAMES: usize = 960; // 20 ms @ 48 kHz; divisible by 3 for 16 kHz downsample
const WAVEFORM_CHUNKS_PER_BAR: u8 = 2; // 40 ms per bar (25 Hz) to match 30 Hz UI refresh without jumping
const MAX_CAPTURE_BUFFER_SAMPLES: usize = CAPTURE_RATE as usize / 4; // 250 ms 上限，抑制时钟漂移累积不同步
const JITTER_BUFFER_SECS: f64 = 0.04; // 40 ms 抖动缓冲，避免 Windows 15.6 ms 调度错拍补零咔哒声
const MAX_CATCHUP_FRAMES: u64 = CAPTURE_RATE as u64 * 2; // 超过 2 秒视为休眠/时钟跳变，跳过挂起空白段
pub const WAVEFORM_BARS: usize = 48;

pub const OUTPUT_RECONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const MIC_FAST_RECONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const MIC_LOW_RATE_RETRY_INTERVAL: Duration = Duration::from_secs(3);
pub const DEFAULT_DEVICE_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// 录音设备选择策略：明确区分「跟随系统默认」与「锁定指定设备」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceSelection {
    FollowDefault,
    Explicit(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectCandidate {
    SameDevice(String),
    SystemDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectAction {
    RetryAfter(Duration),
    ContinueDegradedLowRate(Duration),
    StopRecording,
}

/// 计算流中断后的重连尝试顺序：优先尝试原设备，失败后回落至系统默认设备。
pub fn reconnect_attempt_order(
    selection: &DeviceSelection,
    active_device_id: Option<&str>,
) -> Vec<ReconnectCandidate> {
    let mut order = Vec::with_capacity(2);
    let preferred_same = match selection {
        DeviceSelection::Explicit(id) if !id.is_empty() => Some(id.as_str()),
        _ => active_device_id.filter(|s| !s.is_empty()),
    };
    if let Some(id) = preferred_same {
        order.push(ReconnectCandidate::SameDevice(id.to_string()));
    }
    order.push(ReconnectCandidate::SystemDefault);
    order
}

/// 根据设备类型、已重试时长与尝试次数决策下一步重连动作。
pub fn decide_reconnect_action(
    is_system: bool,
    elapsed: Duration,
    attempt: u32,
) -> ReconnectAction {
    let budget = if is_system {
        OUTPUT_RECONNECT_TIMEOUT
    } else {
        MIC_FAST_RECONNECT_TIMEOUT
    };
    if elapsed < budget {
        let delay = if attempt < 2 {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(500)
        };
        ReconnectAction::RetryAfter(delay)
    } else if is_system {
        ReconnectAction::StopRecording
    } else {
        ReconnectAction::ContinueDegradedLowRate(MIC_LOW_RATE_RETRY_INTERVAL)
    }
}

/// 仅当选择策略为「跟随系统默认」且默认设备 ID 发生变更时，返回应切换的新设备 ID。
pub fn should_switch_for_default_change(
    selection: &DeviceSelection,
    active_device_id: Option<&str>,
    current_default_id: Option<&str>,
) -> Option<String> {
    if !matches!(selection, DeviceSelection::FollowDefault) {
        return None;
    }
    let def = current_default_id.filter(|s| !s.is_empty())?;
    if active_device_id == Some(def) {
        None
    } else {
        Some(def.to_string())
    }
}

/// 判断写入中断后落盘文件是否已包含有效音频内容。
pub fn has_recorded_audio(format: OutputFormat, frames_written_48k: u64, file_size_bytes: u64) -> bool {
    if frames_written_48k == 0 {
        return false;
    }
    match format {
        OutputFormat::Mp3 => file_size_bytes > 0,
        OutputFormat::Wav => file_size_bytes > 44,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Mp3,
    Wav,
}

impl OutputFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
        }
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3 单声道 48000 Hz",
            Self::Wav => "WAV 16-bit PCM 单声道 16000 Hz",
        }
    }

    #[allow(dead_code)]
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3 · 48kHz",
            Self::Wav => "WAV · 16kHz",
        }
    }

    pub fn out_rate(self) -> u32 {
        match self {
            Self::Mp3 => 48_000,
            Self::Wav => 16_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DeviceSnapshot {
    pub outputs: Vec<AudioDeviceInfo>,
    pub inputs: Vec<AudioDeviceInfo>,
    pub default_output_id: Option<String>,
    pub default_input_id: Option<String>,
}

#[derive(Debug)]
pub struct RecorderMetrics {
    sys_level: AtomicU32,
    mic_level: AtomicU32,
    pub frames_written: AtomicU64,
    pub bytes_written: AtomicU64,
    waveform: Mutex<VecDeque<f32>>,
    warnings: Mutex<Vec<String>>,
    live_sys_warning: Mutex<Option<String>>,
    live_mic_warning: Mutex<Option<String>>,
    pub stopped_unexpectedly: AtomicBool,
}

impl RecorderMetrics {
    pub fn new() -> Self {
        let mut wf = VecDeque::with_capacity(WAVEFORM_BARS);
        wf.resize(WAVEFORM_BARS, 0.0);
        Self {
            sys_level: AtomicU32::new(0.0f32.to_bits()),
            mic_level: AtomicU32::new(0.0f32.to_bits()),
            frames_written: AtomicU64::new(0),
            bytes_written: AtomicU64::new(0),
            waveform: Mutex::new(wf),
            warnings: Mutex::new(Vec::new()),
            live_sys_warning: Mutex::new(None),
            live_mic_warning: Mutex::new(None),
            stopped_unexpectedly: AtomicBool::new(false),
        }
    }

    pub fn set_sys_level(&self, v: f32) {
        self.sys_level.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn sys_level(&self) -> f32 {
        f32::from_bits(self.sys_level.load(Ordering::Relaxed))
    }

    pub fn set_mic_level(&self, v: f32) {
        self.mic_level.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn mic_level(&self) -> f32 {
        f32::from_bits(self.mic_level.load(Ordering::Relaxed))
    }

    pub fn push_waveform(&self, v: f32) {
        if let Ok(mut wf) = self.waveform.lock() {
            if wf.len() >= WAVEFORM_BARS {
                wf.pop_front();
            }
            wf.push_back(v.clamp(0.0, 1.0));
        }
    }

    pub fn waveform_snapshot(&self) -> Vec<f32> {
        self.waveform
            .lock()
            .map(|wf| wf.iter().copied().collect())
            .unwrap_or_else(|_| vec![0.0; WAVEFORM_BARS])
    }

    pub fn push_warning(&self, msg: String) {
        if let Ok(mut w) = self.warnings.lock() {
            if !w.contains(&msg) {
                w.push(msg);
            }
        }
    }

    pub fn set_live_warning(&self, is_system: bool, msg: Option<String>) {
        let slot = if is_system {
            &self.live_sys_warning
        } else {
            &self.live_mic_warning
        };
        if let Ok(mut guard) = slot.lock() {
            *guard = msg;
        }
    }

    pub fn warnings_snapshot(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(g) = self.live_sys_warning.lock()
            && let Some(msg) = g.as_ref()
        {
            out.push(msg.clone());
        }
        if let Ok(g) = self.live_mic_warning.lock()
            && let Some(msg) = g.as_ref()
            && !out.contains(msg)
        {
            out.push(msg.clone());
        }
        if let Ok(w) = self.warnings.lock() {
            for msg in w.iter() {
                if !out.contains(msg) {
                    out.push(msg.clone());
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct RecordingConfig {
    pub output_selection: DeviceSelection,
    pub input_selection: DeviceSelection,
    pub include_mic: bool,
    pub format: OutputFormat,
    pub output_override: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct RecordingResult {
    pub path: PathBuf,
    pub duration_secs: f64,
    /// 为 `true` 表示停录异常回落导致实际时长未知，删除时必须二次确认。
    pub duration_unknown: bool,
    pub file_size_bytes: u64,
    pub format: OutputFormat,
    pub warnings: Vec<String>,
    pub write_error: Option<String>,
}

pub struct ActiveRecording {
    stop_flag: Arc<AtomicBool>,
    pub path: PathBuf,
    pub format: OutputFormat,
    pub metrics: Arc<RecorderMetrics>,
    pub started_at: Instant,
    join_handle: Option<JoinHandle<Result<RecordingResult>>>,
}

impl ActiveRecording {
    pub fn start(config: RecordingConfig) -> Result<Self> {
        let out_path = match &config.output_override {
            Some(p) => {
                if let Some(parent) = p.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                p.clone()
            }
            None => platform::next_output_path(&platform::get_recordings_dir(), config.format.ext())?,
        };

        let format = config.format;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let metrics = Arc::new(RecorderMetrics::new());
        let started_at = Instant::now();

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let thread_stop = Arc::clone(&stop_flag);
        let thread_metrics = Arc::clone(&metrics);
        let thread_path = out_path.clone();

        let join_handle = thread::Builder::new()
            .name("war-mixer".into())
            .spawn(move || mixer_loop(config, thread_path, thread_stop, thread_metrics, ready_tx))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                path: out_path,
                format,
                metrics,
                started_at,
                join_handle: Some(join_handle),
            }),
            Ok(Err(err)) => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = join_handle.join();
                Err(err)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = join_handle.join();
                Err(anyhow!("录音引擎初始化线程意外退出"))
            }
        }
    }

    pub fn stop(mut self) -> Result<RecordingResult> {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> Result<RecordingResult> {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.join_handle.take() {
            match handle.join() {
                Ok(res) => res,
                Err(_) => Err(anyhow!("录音后台线程发生异常退出")),
            }
        } else {
            Err(anyhow!("录音会话已停止"))
        }
    }
}

impl Drop for ActiveRecording {
    fn drop(&mut self) {
        if self.join_handle.is_some() {
            let _ = self.stop_inner();
        }
    }
}

/// 在独立 MTA 线程中枚举 WASAPI 活跃的扬声器（Render）和麦克风（Capture）设备，避免干扰 UI 线程 COM 状态。
pub fn enumerate_devices() -> Result<DeviceSnapshot> {
    thread::Builder::new()
        .name("war-enum".into())
        .spawn(|| -> Result<DeviceSnapshot> {
            let _ = wasapi::initialize_mta();
            let enumerator = DeviceEnumerator::new().context("无法初始化 WASAPI 设备枚举器")?;

            let default_output_id = enumerator
                .get_default_device(Direction::Render)
                .ok()
                .and_then(|d| d.get_id().ok());
            let default_input_id = enumerator
                .get_default_device(Direction::Capture)
                .ok()
                .and_then(|d| d.get_id().ok());

            let outputs = collect_devices(&enumerator, Direction::Render, default_output_id.as_deref())?;
            let inputs = collect_devices(&enumerator, Direction::Capture, default_input_id.as_deref())?;

            Ok(DeviceSnapshot {
                outputs,
                inputs,
                default_output_id,
                default_input_id,
            })
        })?
        .join()
        .map_err(|_| anyhow!("枚举音频设备线程异常退出"))?
}

fn collect_devices(
    enumerator: &DeviceEnumerator,
    direction: Direction,
    default_id: Option<&str>,
) -> Result<Vec<AudioDeviceInfo>> {
    let collection = enumerator
        .get_device_collection(direction)
        .with_context(|| format!("获取 {:?} 设备列表失败", direction))?;
    let mut list = Vec::new();
    for dev_res in &collection {
        let Ok(dev) = dev_res else { continue };
        let Ok(id) = dev.get_id() else { continue };
        let name = dev
            .get_friendlyname()
            .unwrap_or_else(|_| "未知音频设备".to_string());
        let is_default = default_id.is_some_and(|def| def == id);
        list.push(AudioDeviceInfo {
            id,
            name,
            is_default,
        });
    }
    list.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.name.cmp(&b.name)));
    Ok(list)
}

enum AudioWriter {
    Mp3 {
        encoder: mp3lame_encoder::Encoder,
        writer: BufWriter<File>,
        pcm_i16: Vec<i16>,
        out_buf: Vec<u8>,
        bytes_written: u64,
    },
    Wav {
        writer: WavWriter<BufWriter<File>>,
        bytes_written: u64,
    },
}

impl AudioWriter {
    fn open(path: &Path, format: OutputFormat) -> Result<Self> {
        let file = File::create(path).with_context(|| format!("无法创建输出文件：{}", path.display()))?;
        let buf_writer = BufWriter::new(file);
        match format {
            OutputFormat::Mp3 => {
                let mut builder = Mp3Builder::new().ok_or_else(|| anyhow!("LAME 编码器内存分配失败"))?;
                builder.set_num_channels(1).map_err(|e| anyhow!("设置 MP3 声道失败：{e}"))?;
                builder.set_sample_rate(CAPTURE_RATE).map_err(|e| anyhow!("设置 MP3 采样率失败：{e}"))?;
                builder.set_brate(Bitrate::Kbps128).map_err(|e| anyhow!("设置 MP3 码率失败：{e}"))?;
                builder.set_mode(Mode::Mono).map_err(|e| anyhow!("设置 MP3 单声道模式失败：{e}"))?;
                builder.set_quality(Quality::Good).map_err(|e| anyhow!("设置 MP3 编码质量失败：{e}"))?;
                let encoder = builder.build().map_err(|e| anyhow!("初始化 LAME 编码器失败：{e}"))?;
                Ok(Self::Mp3 {
                    encoder,
                    writer: buf_writer,
                    pcm_i16: Vec::with_capacity(MIX_CHUNK_FRAMES),
                    out_buf: Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(MIX_CHUNK_FRAMES)),
                    bytes_written: 0,
                })
            }
            OutputFormat::Wav => {
                let spec = WavSpec {
                    channels: 1,
                    sample_rate: format.out_rate(),
                    bits_per_sample: 16,
                    sample_format: SampleFormat::Int,
                };
                let writer = WavWriter::new(buf_writer, spec).context("初始化 WAV 写入器失败")?;
                Ok(Self::Wav {
                    writer,
                    bytes_written: 44,
                })
            }
        }
    }

    fn write_mono_48k(&mut self, samples: &[f32]) -> Result<u64> {
        if samples.is_empty() {
            return Ok(self.approx_bytes());
        }
        match self {
            Self::Mp3 {
                encoder,
                writer,
                pcm_i16,
                out_buf,
                bytes_written,
            } => {
                pcm_i16.clear();
                pcm_i16.extend(samples.iter().map(|&s| f32_to_i16(s)));
                out_buf.clear();
                out_buf.reserve(mp3lame_encoder::max_required_buffer_size(pcm_i16.len()));
                let written = encoder
                    .encode_to_vec(MonoPcm(pcm_i16.as_slice()), out_buf)
                    .map_err(|e| anyhow!("MP3 编码失败：{e}"))?;
                if written > 0 {
                    writer.write_all(&out_buf[..written])?;
                    *bytes_written += written as u64;
                }
                Ok(*bytes_written)
            }
            Self::Wav {
                writer,
                bytes_written,
            } => {
                let ds = downsample_48k_to_16k(samples);
                for &s in &ds {
                    writer.write_sample(f32_to_i16(s))?;
                }
                *bytes_written += (ds.len() * 2) as u64;
                Ok(*bytes_written)
            }
        }
    }

    fn approx_bytes(&self) -> u64 {
        match self {
            Self::Mp3 { bytes_written, .. } | Self::Wav { bytes_written, .. } => *bytes_written,
        }
    }

    fn finish(self) -> Result<()> {
        match self {
            Self::Mp3 {
                mut encoder,
                mut writer,
                mut out_buf,
                ..
            } => {
                out_buf.clear();
                out_buf.reserve(7200 + 1024);
                let flushed = encoder
                    .flush_to_vec::<FlushGap>(&mut out_buf)
                    .map_err(|e| anyhow!("MP3 刷盘失败：{e}"))?;
                if flushed > 0 {
                    writer.write_all(&out_buf[..flushed])?;
                }
                writer.flush()?;
                Ok(())
            }
            Self::Wav { writer, .. } => {
                writer.finalize().context("WAV 封包写入失败")?;
                Ok(())
            }
        }
    }
}

struct MixerPacer {
    origin: Instant,
    base_frames: u64,
}

impl MixerPacer {
    fn new(now: Instant) -> Self {
        Self {
            origin: now,
            base_frames: 0,
        }
    }

    /// 返回当前应写入的目标总帧数，以及是否检测到超过 2 秒的系统休眠/时钟跳变。
    fn target_frames(&mut self, now: Instant, frames_written: u64) -> (u64, bool) {
        let elapsed = now.saturating_duration_since(self.origin).as_secs_f64();
        let buffered_elapsed = (elapsed - JITTER_BUFFER_SECS).max(0.0);
        let target = self.base_frames + (buffered_elapsed * CAPTURE_RATE as f64) as u64;
        if target.saturating_sub(frames_written) > MAX_CATCHUP_FRAMES {
            self.origin = now;
            self.base_frames = frames_written;
            return (frames_written, true);
        }
        (target, false)
    }
}

fn mixer_loop(
    config: RecordingConfig,
    out_path: PathBuf,
    stop_flag: Arc<AtomicBool>,
    metrics: Arc<RecorderMetrics>,
    ready_tx: std::sync::mpsc::Sender<Result<()>>,
) -> Result<RecordingResult> {
    let sys_buf = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(
        MAX_CAPTURE_BUFFER_SAMPLES,
    )));
    let mic_buf = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(
        MAX_CAPTURE_BUFFER_SAMPLES,
    )));
    let sys_alive = Arc::new(AtomicBool::new(true));
    let mic_alive = Arc::new(AtomicBool::new(config.include_mic));

    let (sys_ready_tx, sys_ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    let sys_handle = {
        let selection = config.output_selection.clone();
        let buf = Arc::clone(&sys_buf);
        let stop = Arc::clone(&stop_flag);
        let alive = Arc::clone(&sys_alive);
        let m = Arc::clone(&metrics);
        thread::Builder::new()
            .name("war-sys-cap".into())
            .spawn(move || {
                capture_loop(
                    Direction::Render,
                    Direction::Capture,
                    selection,
                    buf,
                    stop,
                    alive,
                    m,
                    true,
                    sys_ready_tx,
                )
            })?
    };

    if let Err(err) = sys_ready_rx
        .recv()
        .map_err(|_| anyhow!("系统音频采集线程启动失败"))
        .and_then(|r| r)
    {
        stop_flag.store(true, Ordering::Relaxed);
        let _ = sys_handle.join();
        let _ = ready_tx.send(Err(anyhow!("{err}")));
        return Err(err);
    }

    let mic_handle = if config.include_mic {
        let (mic_ready_tx, mic_ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let selection = config.input_selection.clone();
        let buf = Arc::clone(&mic_buf);
        let stop = Arc::clone(&stop_flag);
        let alive = Arc::clone(&mic_alive);
        let m = Arc::clone(&metrics);
        let handle = thread::Builder::new()
            .name("war-mic-cap".into())
            .spawn(move || {
                capture_loop(
                    Direction::Capture,
                    Direction::Capture,
                    selection,
                    buf,
                    stop,
                    alive,
                    m,
                    false,
                    mic_ready_tx,
                )
            })?;

        match mic_ready_rx.recv() {
            Ok(Ok(())) => Some(handle),
            Ok(Err(err)) => {
                mic_alive.store(false, Ordering::Relaxed);
                metrics.set_mic_level(0.0);
                metrics.push_warning(format!("未开启麦克风（{err}），已降级为仅录系统声音。"));
                let _ = handle.join();
                None
            }
            Err(_) => {
                mic_alive.store(false, Ordering::Relaxed);
                metrics.set_mic_level(0.0);
                metrics.push_warning("麦克风初始化异常，已降级为仅录系统声音。".to_string());
                let _ = handle.join();
                None
            }
        }
    } else {
        None
    };

    // 音频流就绪后再创建目标文件，避免启动失败时残留 0B/44B 坏文件
    let mut writer = match AudioWriter::open(&out_path, config.format) {
        Ok(w) => w,
        Err(err) => {
            stop_flag.store(true, Ordering::Relaxed);
            let _ = sys_handle.join();
            if let Some(mh) = mic_handle {
                let _ = mh.join();
            }
            let _ = ready_tx.send(Err(anyhow!("{err}")));
            return Err(err);
        }
    };

    let had_mic = mic_handle.is_some();
    let _ = ready_tx.send(Ok(()));

    let mut pacer = MixerPacer::new(Instant::now());
    let mut frames_written_48k: u64 = 0;
    let mut sys_chunk = vec![0.0f32; MIX_CHUNK_FRAMES];
    let mut mic_chunk = vec![0.0f32; MIX_CHUNK_FRAMES];
    let mut mixed_chunk = vec![0.0f32; MIX_CHUNK_FRAMES];
    let mut waveform_acc_peak = 0.0f32;
    let mut waveform_acc_chunks: u8 = 0;
    let mut io_err: Option<anyhow::Error> = None;

    while !stop_flag.load(Ordering::Relaxed) {
        if !sys_alive.load(Ordering::Relaxed) {
            metrics.stopped_unexpectedly.store(true, Ordering::Relaxed);
            metrics.push_warning("系统声音采集流已中断且未能重连，已自动停止录音。".to_string());
            stop_flag.store(true, Ordering::Relaxed);
            break;
        }

        let (target_frames, jumped) = pacer.target_frames(Instant::now(), frames_written_48k);
        if jumped {
            metrics.push_warning("检测到系统休眠或时钟跳变，已跳过挂起空白段。".to_string());
            continue;
        }

        if target_frames.saturating_sub(frames_written_48k) >= MIX_CHUNK_FRAMES as u64 {
            drain_chunk(&sys_buf, &mut sys_chunk);
            if mic_alive.load(Ordering::Relaxed) {
                drain_chunk(&mic_buf, &mut mic_chunk);
                for i in 0..MIX_CHUNK_FRAMES {
                    mixed_chunk[i] = mix_frame(sys_chunk[i], mic_chunk[i]);
                }
            } else {
                mixed_chunk.copy_from_slice(&sys_chunk);
            }

            waveform_acc_peak = waveform_acc_peak.max(compute_level(&mixed_chunk));
            waveform_acc_chunks += 1;
            if waveform_acc_chunks >= WAVEFORM_CHUNKS_PER_BAR {
                metrics.push_waveform(waveform_acc_peak);
                waveform_acc_peak = 0.0;
                waveform_acc_chunks = 0;
            }
            match writer.write_mono_48k(&mixed_chunk) {
                Ok(bytes) => {
                    frames_written_48k += MIX_CHUNK_FRAMES as u64;
                    metrics
                        .frames_written
                        .store(frames_written_48k, Ordering::Relaxed);
                    metrics.bytes_written.store(bytes, Ordering::Relaxed);
                }
                Err(err) => {
                    metrics.stopped_unexpectedly.store(true, Ordering::Relaxed);
                    stop_flag.store(true, Ordering::Relaxed);
                    io_err = Some(err);
                    break;
                }
            }
        } else {
            thread::sleep(Duration::from_millis(8));
        }
    }

    // 无论正常停录还是写入异常，均先置位并回收全部采集线程，杜绝 WASAPI 线程泄漏
    stop_flag.store(true, Ordering::Relaxed);
    let _ = sys_handle.join();
    if let Some(mh) = mic_handle {
        let _ = mh.join();
    }

    // 未发生写入错误时排空系统声与麦克风残留尾音（含系统静音但人声说话的最后残片）
    if io_err.is_none() {
        for _ in 0..20 {
            let sys_avail = sys_buf.lock().map(|b| b.len()).unwrap_or(0);
            let mic_avail = if had_mic {
                mic_buf.lock().map(|b| b.len()).unwrap_or(0)
            } else {
                0
            };
            let avail = sys_avail.max(mic_avail);
            if avail == 0 {
                break;
            }
            let chunk_len = if avail >= MIX_CHUNK_FRAMES {
                MIX_CHUNK_FRAMES
            } else {
                // 向上对齐 3 的倍数，保证 WAV 48k->16k 降采样不丢尾帧
                avail.div_ceil(3) * 3
            };
            drain_chunk(&sys_buf, &mut sys_chunk[..chunk_len]);
            if had_mic {
                drain_chunk(&mic_buf, &mut mic_chunk[..chunk_len]);
                for i in 0..chunk_len {
                    mixed_chunk[i] = mix_frame(sys_chunk[i], mic_chunk[i]);
                }
            } else {
                mixed_chunk[..chunk_len].copy_from_slice(&sys_chunk[..chunk_len]);
            }
            match writer.write_mono_48k(&mixed_chunk[..chunk_len]) {
                Ok(bytes) => {
                    frames_written_48k += chunk_len as u64;
                    metrics
                        .frames_written
                        .store(frames_written_48k, Ordering::Relaxed);
                    metrics.bytes_written.store(bytes, Ordering::Relaxed);
                }
                Err(err) => {
                    metrics.stopped_unexpectedly.store(true, Ordering::Relaxed);
                    io_err = Some(err);
                    break;
                }
            }
        }
    }

    finalize_recording_writer(
        writer,
        out_path,
        config.format,
        frames_written_48k,
        io_err,
        &metrics,
    )
}

/// 统一封包写入器：即使中途发生磁盘写入错误也尽量刷盘/修复 WAV 头，若已录有有效音频则保留为可保存片段。
fn finalize_recording_writer(
    writer: AudioWriter,
    out_path: PathBuf,
    format: OutputFormat,
    frames_written_48k: u64,
    mut io_err: Option<anyhow::Error>,
    metrics: &RecorderMetrics,
) -> Result<RecordingResult> {
    if let Err(finish_err) = writer.finish() {
        if io_err.is_none() {
            io_err = Some(finish_err);
        }
    }
    if io_err.is_some() && format == OutputFormat::Wav {
        let _ = platform::repair_wav_header_if_needed(&out_path);
    }

    let file_size_bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    metrics.bytes_written.store(file_size_bytes, Ordering::Relaxed);

    if let Some(err) = io_err {
        if has_recorded_audio(format, frames_written_48k, file_size_bytes) {
            let err_text = err.to_string();
            metrics.push_warning(format!(
                "写入录音文件失败（{err_text}），已封包保留已录制的片段，请确认保存。"
            ));
            let duration_secs = frames_written_48k as f64 / CAPTURE_RATE as f64;
            return Ok(RecordingResult {
                path: out_path,
                duration_secs,
                duration_unknown: false,
                file_size_bytes,
                format,
                warnings: metrics.warnings_snapshot(),
                write_error: Some(err_text),
            });
        }
        return Err(err);
    }

    let duration_secs = frames_written_48k as f64 / CAPTURE_RATE as f64;
    Ok(RecordingResult {
        path: out_path,
        duration_secs,
        duration_unknown: false,
        file_size_bytes,
        format,
        warnings: metrics.warnings_snapshot(),
        write_error: None,
    })
}

fn drain_chunk(buf: &Mutex<VecDeque<f32>>, out: &mut [f32]) {
    out.fill(0.0);
    if let Ok(mut q) = buf.lock() {
        let n = out.len().min(q.len());
        for slot in &mut out[..n] {
            if let Some(s) = q.pop_front() {
                *slot = s;
            }
        }
    }
}

/// 可被停录信号在 50ms 内中断的休眠，避免重连退避期间停止录音发生阻塞/死锁。
fn sleep_interruptible(duration: Duration, stop_flag: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while !stop_flag.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let step = (deadline - now).min(Duration::from_millis(50));
        thread::sleep(step);
    }
    true
}

struct ActiveCaptureStream {
    audio_client: AudioClient,
    capture_client: wasapi::AudioCaptureClient,
    h_event: wasapi::Handle,
    active_device_id: Option<String>,
    channels: usize,
    sample_type: SampleType,
    bits_per_sample: u16,
    valid_bits: u16,
    resampler: LinearResampler,
}

impl ActiveCaptureStream {
    fn from_opened(
        audio_client: AudioClient,
        capture_client: wasapi::AudioCaptureClient,
        h_event: wasapi::Handle,
        active_fmt: WaveFormat,
        active_device_id: Option<String>,
    ) -> Result<Self> {
        audio_client
            .start_stream()
            .map_err(|err| anyhow!("启动音频流失败：{err}"))?;
        let channels = active_fmt.get_nchannels() as usize;
        let src_rate = active_fmt.get_samplespersec();
        let sample_type = active_fmt.get_subformat().unwrap_or(SampleType::Float);
        let bits_per_sample = active_fmt.get_bitspersample();
        let valid_bits = active_fmt.get_validbitspersample();
        Ok(Self {
            audio_client,
            capture_client,
            h_event,
            active_device_id,
            channels,
            sample_type,
            bits_per_sample,
            valid_bits,
            resampler: LinearResampler::new(src_rate, CAPTURE_RATE),
        })
    }

    fn stop_and_drop(self) {
        let _ = self.audio_client.stop_stream();
    }
}

fn query_default_device_id(enumerator: &DeviceEnumerator, device_dir: Direction) -> Option<String> {
    enumerator
        .get_default_device(device_dir)
        .ok()
        .and_then(|d| d.get_id().ok())
}

fn open_capture_from_candidates(
    device_dir: Direction,
    stream_dir: Direction,
    candidates: &[ReconnectCandidate],
) -> Result<(ActiveCaptureStream, bool)> {
    let enumerator = DeviceEnumerator::new().context("创建 WASAPI 枚举器失败")?;
    let mut last_err: Option<anyhow::Error> = None;

    for (idx, cand) in candidates.iter().enumerate() {
        let device_res = match cand {
            ReconnectCandidate::SameDevice(id) => enumerator
                .get_device(id)
                .map_err(|e| anyhow!("获取设备失败：{e}")),
            ReconnectCandidate::SystemDefault => enumerator
                .get_default_device(device_dir)
                .map_err(|e| anyhow!("无法获取系统默认音频设备：{e}")),
        };
        let device = match device_res {
            Ok(d) => d,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        let opened_id = device.get_id().ok();
        match open_capture_on_device(&device, stream_dir).and_then(|(c, cap, ev, fmt)| {
            ActiveCaptureStream::from_opened(c, cap, ev, fmt, opened_id)
        }) {
            Ok(stream) => {
                let fell_back = idx > 0 && matches!(cand, ReconnectCandidate::SystemDefault);
                return Ok((stream, fell_back));
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow!("无法打开任何可用音频设备")))
}

#[allow(clippy::too_many_arguments)]
fn capture_loop(
    device_dir: Direction,
    stream_dir: Direction,
    selection: DeviceSelection,
    out_buf: Arc<Mutex<VecDeque<f32>>>,
    stop_flag: Arc<AtomicBool>,
    alive_flag: Arc<AtomicBool>,
    metrics: Arc<RecorderMetrics>,
    is_system: bool,
    ready_tx: std::sync::mpsc::Sender<Result<()>>,
) {
    let _ = wasapi::initialize_mta();

    let initial_candidates = match &selection {
        DeviceSelection::Explicit(id) if !id.is_empty() => vec![
            ReconnectCandidate::SameDevice(id.clone()),
            ReconnectCandidate::SystemDefault,
        ],
        _ => vec![ReconnectCandidate::SystemDefault],
    };

    let (mut stream, fell_back_to_default) =
        match open_capture_from_candidates(device_dir, stream_dir, &initial_candidates) {
            Ok(v) => v,
            Err(err) => {
                alive_flag.store(false, Ordering::Relaxed);
                let _ = ready_tx.send(Err(err));
                return;
            }
        };

    if fell_back_to_default {
        let tag = if is_system { "输出" } else { "麦克风" };
        metrics.push_warning(format!("所选{tag}设备不可用，已自动切换为系统默认设备。"));
    }

    let _ = ready_tx.send(Ok(()));

    let mut raw_bytes: VecDeque<u8> = VecDeque::with_capacity(65_536);
    let mut smoothed_level = 0.0f32;
    let mut last_default_check = Instant::now();
    let mut enumerator = DeviceEnumerator::new().ok();

    while !stop_flag.load(Ordering::Relaxed) {
        let _ = stream.h_event.wait_for_event(50);
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }

        let mut received_any = false;
        let mut stream_err: Option<String> = None;

        loop {
            match stream.capture_client.get_next_packet_size() {
                Ok(Some(0)) | Ok(None) => break,
                Ok(Some(_)) => {
                    raw_bytes.clear();
                    match stream.capture_client.read_from_device_to_deque(&mut raw_bytes) {
                        Ok(_) if !raw_bytes.is_empty() => {
                            received_any = true;
                            let bytes_slice = raw_bytes.make_contiguous();
                            let interleaved = decode_pcm_to_f32(
                                bytes_slice,
                                stream.sample_type,
                                stream.bits_per_sample,
                                stream.valid_bits,
                            );
                            let mono = to_mono_f32(&interleaved, stream.channels);
                            let mono_48k = stream.resampler.process(&mono);

                            let lvl = compute_level(&mono_48k);
                            smoothed_level = smoothed_level * 0.45 + lvl * 0.55;
                            if is_system {
                                metrics.set_sys_level(smoothed_level);
                            } else {
                                metrics.set_mic_level(smoothed_level);
                            }

                            if let Ok(mut q) = out_buf.lock() {
                                let overflow =
                                    (q.len() + mono_48k.len()).saturating_sub(MAX_CAPTURE_BUFFER_SAMPLES);
                                if overflow > 0 {
                                    let drop_n = overflow.min(q.len());
                                    q.drain(..drop_n);
                                }
                                q.extend(mono_48k);
                            }
                        }
                        Ok(_) => break,
                        Err(err) => {
                            stream_err = Some(err.to_string());
                            break;
                        }
                    }
                }
                Err(err) => {
                    stream_err = Some(err.to_string());
                    break;
                }
            }
        }

        // 流出错时：立即停止并释放旧流，按重连策略原地重试（不派生新线程、无句柄泄漏）
        if let Some(err_msg) = stream_err {
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            let prev_id = stream.active_device_id.clone();
            stream.stop_and_drop();
            raw_bytes.clear();
            smoothed_level = 0.0;
            if is_system {
                metrics.set_sys_level(0.0);
                metrics.set_live_warning(
                    true,
                    Some("系统输出设备已中断，正在尝试重连（最多 10 秒）…".to_string()),
                );
            } else {
                alive_flag.store(false, Ordering::Relaxed);
                metrics.set_mic_level(0.0);
                metrics.set_live_warning(
                    false,
                    Some("麦克风已断开，正在尝试重连…".to_string()),
                );
            }

            let reconnect_started = Instant::now();
            let mut attempt: u32 = 0;
            let mut degraded_logged = false;

            let reconnected = loop {
                if stop_flag.load(Ordering::Relaxed) {
                    break None;
                }
                let cands = reconnect_attempt_order(&selection, prev_id.as_deref());
                match open_capture_from_candidates(device_dir, stream_dir, &cands) {
                    Ok((new_stream, fell_back)) => {
                        metrics.set_live_warning(is_system, None);
                        if !is_system {
                            // 清除断开前的旧缓冲并恢复混音
                            if let Ok(mut q) = out_buf.lock() {
                                q.clear();
                            }
                            alive_flag.store(true, Ordering::Relaxed);
                        }
                        if fell_back {
                            let tag = if is_system { "输出" } else { "麦克风" };
                            metrics.push_warning(format!(
                                "原{tag}设备已断开，已自动切换至系统默认设备继续录制。"
                            ));
                        }
                        break Some(new_stream);
                    }
                    Err(_) => match decide_reconnect_action(
                        is_system,
                        reconnect_started.elapsed(),
                        attempt,
                    ) {
                        ReconnectAction::RetryAfter(delay) => {
                            attempt = attempt.saturating_add(1);
                            if sleep_interruptible(delay, &stop_flag) {
                                break None;
                            }
                        }
                        ReconnectAction::ContinueDegradedLowRate(delay) => {
                            metrics.set_live_warning(
                                false,
                                Some("麦克风已断开，当前仅录系统声音（正在后台重试）".to_string()),
                            );
                            if !degraded_logged {
                                degraded_logged = true;
                                metrics.push_warning(format!(
                                    "麦克风采集流中断（{err_msg}），已降级为仅录系统声音并持续后台重试。"
                                ));
                            }
                            attempt = attempt.saturating_add(1);
                            if sleep_interruptible(delay, &stop_flag) {
                                break None;
                            }
                        }
                        ReconnectAction::StopRecording => {
                            metrics.set_live_warning(true, None);
                            metrics.push_warning(format!(
                                "系统声音采集流中断（{err_msg}），10 秒内未能恢复，已停止录音。"
                            ));
                            alive_flag.store(false, Ordering::Relaxed);
                            return;
                        }
                    },
                }
            };

            match reconnected {
                Some(new_stream) => {
                    stream = new_stream;
                    last_default_check = Instant::now();
                    continue;
                }
                None => {
                    alive_flag.store(false, Ordering::Relaxed);
                    return;
                }
            }
        }

        // 「跟随系统默认」模式下约每秒检测一次默认设备是否切换，变化时无缝重开流并重置重采样器
        if matches!(selection, DeviceSelection::FollowDefault)
            && last_default_check.elapsed() >= DEFAULT_DEVICE_POLL_INTERVAL
        {
            last_default_check = Instant::now();
            if enumerator.is_none() {
                enumerator = DeviceEnumerator::new().ok();
            }
            let current_default = enumerator
                .as_ref()
                .and_then(|e| query_default_device_id(e, device_dir));
            if let Some(new_default_id) = should_switch_for_default_change(
                &selection,
                stream.active_device_id.as_deref(),
                current_default.as_deref(),
            ) {
                let switch_cands = [
                    ReconnectCandidate::SameDevice(new_default_id),
                    ReconnectCandidate::SystemDefault,
                ];
                // 先打开新流，仅在打开成功时再停掉旧流，避免切换瞬间失败白丢现有采集流
                if let Ok((new_stream, _)) =
                    open_capture_from_candidates(device_dir, stream_dir, &switch_cands)
                {
                    stream.stop_and_drop();
                    raw_bytes.clear();
                    stream = new_stream;
                    continue;
                }
            }
        }

        if !received_any {
            smoothed_level *= 0.72;
            if smoothed_level < 0.005 {
                smoothed_level = 0.0;
            }
            if is_system {
                metrics.set_sys_level(smoothed_level);
            } else {
                metrics.set_mic_level(smoothed_level);
            }
        }
    }

    stream.stop_and_drop();
    alive_flag.store(false, Ordering::Relaxed);
}

fn open_capture_on_device(
    device: &wasapi::Device,
    stream_dir: Direction,
) -> Result<(AudioClient, wasapi::AudioCaptureClient, wasapi::Handle, WaveFormat)> {
    let mut client = device.get_iaudioclient().context("激活 IAudioClient 失败")?;
    let mix_fmt = client.get_mixformat().context("读取设备 MixFormat 失败")?;
    let native_channels = (mix_fmt.get_nchannels() as usize).max(1);

    let desired_fmt = WaveFormat::new(
        32,
        32,
        SampleType::Float,
        CAPTURE_RATE as usize,
        native_channels,
        None,
    );
    let desired_mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 200_000,
    };

    let active_fmt = if client
        .initialize_client(&desired_fmt, stream_dir, desired_mode, None)
        .is_ok()
    {
        desired_fmt
    } else {
        // 部分驱动拒绝 autoconvert 时，重新激活客户端并用原生格式采集后在软件层重采样
        client = device.get_iaudioclient()?;
        let native_mode = StreamMode::EventsShared {
            autoconvert: false,
            buffer_duration_hns: 200_000,
        };
        client
            .initialize_client(&mix_fmt, stream_dir, native_mode, None)
            .with_context(|| format!("初始化 WASAPI 流失败（{}）", mix_fmt))?;
        mix_fmt
    };

    let h_event = client.set_get_eventhandle().context("创建 WASAPI 事件句柄失败")?;
    let capture_client = client
        .get_audiocaptureclient()
        .context("获取 IAudioCaptureClient 失败")?;

    Ok((client, capture_client, h_event, active_fmt))
}

fn decode_pcm_to_f32(
    bytes: &[u8],
    sample_type: SampleType,
    bits_per_sample: u16,
    valid_bits: u16,
) -> Vec<f32> {
    match (sample_type, bits_per_sample) {
        (SampleType::Float, 32) => bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
        (SampleType::Float, 64) => bytes
            .chunks_exact(8)
            .map(|c| f64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]) as f32)
            .collect(),
        (SampleType::Int, 16) => bytes
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
            .collect(),
        (SampleType::Int, 24) => bytes
            .chunks_exact(3)
            .map(|c| {
                let raw = ((c[0] as i32) | ((c[1] as i32) << 8) | ((c[2] as i32) << 16)) << 8 >> 8;
                raw as f32 / 8_388_608.0
            })
            .collect(),
        (SampleType::Int, 32) => {
            let divisor = if valid_bits == 24 {
                8_388_608.0
            } else {
                2_147_483_648.0
            };
            bytes
                .chunks_exact(4)
                .map(|c| {
                    let v = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    let shifted = if valid_bits == 24 { v >> 8 } else { v };
                    shifted as f32 / divisor
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// 将多声道交错 PCM 采样下混为单声道 f32。
pub fn to_mono_f32(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / channels;
    let mut out = Vec::with_capacity(frames);
    let inv = 1.0 / channels as f32;
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().sum();
        out.push(sum * inv);
    }
    out
}

/// 保持跨包相位的线性重采样器（用于设备拒绝 48kHz 自动转换时的兜底），避免包边界咔哒声与采样率漂移。
struct LinearResampler {
    src_rate: u32,
    dst_rate: u32,
    pos: f64,
    prev: Option<f32>,
}

impl LinearResampler {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self {
            src_rate,
            dst_rate,
            pos: 0.0,
            prev: None,
        }
    }

    fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        if samples.is_empty()
            || self.src_rate == 0
            || self.dst_rate == 0
            || self.src_rate == self.dst_rate
        {
            return samples.to_vec();
        }
        let step = self.src_rate as f64 / self.dst_rate as f64;
        let est = ((samples.len() as f64) / step).ceil() as usize + 2;
        let mut out = Vec::with_capacity(est);
        let last_idx = (samples.len() - 1) as f64;
        while self.pos < last_idx {
            let val = if self.pos < 0.0 {
                let frac = (self.pos + 1.0) as f32;
                let prev = self.prev.unwrap_or(samples[0]);
                prev * (1.0 - frac) + samples[0] * frac
            } else {
                let idx = self.pos as usize;
                let frac = (self.pos - idx as f64) as f32;
                samples[idx] * (1.0 - frac) + samples[idx + 1] * frac
            };
            out.push(val);
            self.pos += step;
        }
        self.prev = Some(samples[samples.len() - 1]);
        self.pos -= samples.len() as f64;
        out
    }
}

/// 线性重采样（仅当设备拒绝 48kHz 自动转换时作为兜底）。
#[allow(dead_code)]
pub fn resample_linear(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 || src_rate == dst_rate {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as f64) * (dst_rate as f64) / (src_rate as f64)).round() as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let last_idx = samples.len() - 1;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = (pos as usize).min(last_idx);
        let next = (idx + 1).min(last_idx);
        let frac = (pos - idx as f64) as f32;
        out.push(samples[idx] * (1.0 - frac) + samples[next] * frac);
    }
    out
}

/// 与 Python 版对齐：每 3 个 48kHz 采样取均值降采样至 16kHz。
pub fn downsample_48k_to_16k(mono: &[f32]) -> Vec<f32> {
    let usable = (mono.len() / 3) * 3;
    let mut out = Vec::with_capacity(usable / 3);
    for tri in mono[..usable].chunks_exact(3) {
        out.push((tri[0] + tri[1] + tri[2]) / 3.0);
    }
    out
}

#[inline]
pub fn mix_frame(sys: f32, mic: f32) -> f32 {
    (sys + mic).clamp(-1.0, 1.0)
}

#[inline]
fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// 计算面向 UI 电平表的感知幅度（0.0..=1.0）。
pub fn compute_level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    let rms = (sum_sq / samples.len() as f32).sqrt();
    // 会议人声通常 RMS 在 0.01~0.25 之间，映射到直观的电平条高度
    (rms * 3.2).sqrt().clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_mono_f32() {
        assert_eq!(to_mono_f32(&[0.25, -0.5], 1), vec![0.25, -0.5]);
        let stereo = to_mono_f32(&[1.0, 0.0, 0.5, 0.5], 2);
        assert_eq!(stereo, vec![0.5, 0.5]);
        let six = to_mono_f32(&[1.0; 12], 6);
        assert_eq!(six.len(), 2);
        assert!((six[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_downsample_48k_to_16k() {
        assert!(downsample_48k_to_16k(&[]).is_empty());
        let ds = downsample_48k_to_16k(&[1.0; 4802]);
        assert_eq!(ds.len(), 1600);
        assert!((ds[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_resample_linear_and_mix() {
        let up = resample_linear(&[0.0, 1.0], 24_000, 48_000);
        assert_eq!(up.len(), 4);
        assert_eq!(mix_frame(0.8, 0.6), 1.0);
        assert_eq!(mix_frame(-0.7, -0.5), -1.0);
        assert!(compute_level(&[]) == 0.0);
        assert!(compute_level(&[0.25; 64]) > 0.5);
    }

    #[test]
    fn test_streaming_linear_resampler_no_drift() {
        let mut r = LinearResampler::new(44_100, 48_000);
        let mut total = 0usize;
        // 100 包 × 441 采样 = 恰好 1.0s @ 44.1kHz，输出应贴近 48,000 采样且无累积漂移
        for _ in 0..100 {
            let out = r.process(&[0.5f32; 441]);
            for &s in &out {
                assert!((s - 0.5).abs() < 1e-5);
            }
            total += out.len();
        }
        assert!((47_998..=48_001).contains(&total), "unexpected total={total}");
    }

    #[test]
    fn test_mixer_pacer_jitter_and_sleep_jump() {
        let t0 = Instant::now();
        let mut pacer = MixerPacer::new(t0);
        // 40ms 抖动预缓冲期内目标帧数为 0
        assert_eq!(pacer.target_frames(t0 + Duration::from_millis(20), 0), (0, false));
        // 60ms 时目标帧数推进到 20ms (960 帧)
        let (target, jumped) = pacer.target_frames(t0 + Duration::from_millis(60), 0);
        assert!(!jumped);
        assert!((950..=970).contains(&target));
        // 休眠 10 分钟后触发时钟跳变保护，不补写数十分钟纯静音
        let (target_after_sleep, jumped_after_sleep) =
            pacer.target_frames(t0 + Duration::from_secs(600), 960);
        assert!(jumped_after_sleep);
        assert_eq!(target_after_sleep, 960);
    }

    #[test]
    fn test_mp3_and_wav_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("war_audio_test_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let samples = vec![0.1f32; CAPTURE_RATE as usize / 5]; // 0.2s

        let mp3_path = tmp.join("test.mp3");
        let mut mp3_writer = AudioWriter::open(&mp3_path, OutputFormat::Mp3).unwrap();
        mp3_writer.write_mono_48k(&samples).unwrap();
        mp3_writer.finish().unwrap();
        assert!(std::fs::metadata(&mp3_path).unwrap().len() > 1000);

        let wav_path = tmp.join("test.wav");
        let mut wav_writer = AudioWriter::open(&wav_path, OutputFormat::Wav).unwrap();
        wav_writer.write_mono_48k(&samples).unwrap();
        wav_writer.finish().unwrap();
        let wav_bytes = std::fs::metadata(&wav_path).unwrap().len();
        assert!(wav_bytes > 44);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_reconnect_and_default_follow_decisions() {
        // 显式设备重连顺序：先原设备，再系统默认
        let order_exp =
            reconnect_attempt_order(&DeviceSelection::Explicit("dev-a".into()), Some("dev-a"));
        assert_eq!(
            order_exp,
            vec![
                ReconnectCandidate::SameDevice("dev-a".into()),
                ReconnectCandidate::SystemDefault,
            ]
        );
        // 跟随默认模式但已知先前活跃设备：同样先原设备再默认
        let order_follow = reconnect_attempt_order(&DeviceSelection::FollowDefault, Some("dev-b"));
        assert_eq!(
            order_follow,
            vec![
                ReconnectCandidate::SameDevice("dev-b".into()),
                ReconnectCandidate::SystemDefault,
            ]
        );
        // 无历史活跃设备 ID：直接尝试系统默认
        assert_eq!(
            reconnect_attempt_order(&DeviceSelection::FollowDefault, None),
            vec![ReconnectCandidate::SystemDefault]
        );

        // 输出设备：10s 内短退避重试，10s 后停止录音
        assert_eq!(
            decide_reconnect_action(true, Duration::from_secs(0), 0),
            ReconnectAction::RetryAfter(Duration::from_millis(250))
        );
        assert_eq!(
            decide_reconnect_action(true, Duration::from_secs(5), 4),
            ReconnectAction::RetryAfter(Duration::from_millis(500))
        );
        assert_eq!(
            decide_reconnect_action(true, Duration::from_secs(10), 20),
            ReconnectAction::StopRecording
        );

        // 麦克风：10s 内快速重试，10s 后继续降级低频重试，绝不中断录音
        assert_eq!(
            decide_reconnect_action(false, Duration::from_secs(3), 5),
            ReconnectAction::RetryAfter(Duration::from_millis(500))
        );
        assert_eq!(
            decide_reconnect_action(false, Duration::from_secs(10), 20),
            ReconnectAction::ContinueDegradedLowRate(MIC_LOW_RATE_RETRY_INTERVAL)
        );

        // 默认切换策略：仅 FollowDefault 且默认 ID 变动时切换；Explicit 始终不切换
        assert_eq!(
            should_switch_for_default_change(
                &DeviceSelection::FollowDefault,
                Some("dev-a"),
                Some("dev-b")
            ),
            Some("dev-b".to_string())
        );
        assert_eq!(
            should_switch_for_default_change(
                &DeviceSelection::FollowDefault,
                Some("dev-a"),
                Some("dev-a")
            ),
            None
        );
        assert_eq!(
            should_switch_for_default_change(
                &DeviceSelection::Explicit("dev-a".into()),
                Some("dev-a"),
                Some("dev-b")
            ),
            None
        );
    }

    #[test]
    fn test_write_error_salvages_partial_audio_and_flags_write_error() {
        let tmp = std::env::temp_dir().join(format!("war_salvage_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let samples = vec![0.15f32; CAPTURE_RATE as usize / 4]; // 0.25s

        // WAV 写入中途出错：应封包/修复头部、保留可播放片段、并标记 write_error
        let wav_path = tmp.join("partial.wav");
        let mut wav_writer = AudioWriter::open(&wav_path, OutputFormat::Wav).unwrap();
        wav_writer.write_mono_48k(&samples).unwrap();
        let metrics = RecorderMetrics::new();
        let res = finalize_recording_writer(
            wav_writer,
            wav_path.clone(),
            OutputFormat::Wav,
            samples.len() as u64,
            Some(anyhow!("模拟磁盘已满")),
            &metrics,
        )
        .expect("partial WAV should be salvaged");
        assert!(res.write_error.as_deref().is_some_and(|e| e.contains("磁盘已满")));
        assert!(res.file_size_bytes > 44);
        assert!(!res.warnings.is_empty());
        let reader = hound::WavReader::open(&wav_path).expect("salvaged WAV must be readable");
        assert!(reader.duration() > 0);

        // 0 帧写入错误：无可保留音频，直接返回 Err
        let empty_path = tmp.join("empty.mp3");
        let mp3_writer = AudioWriter::open(&empty_path, OutputFormat::Mp3).unwrap();
        let metrics_empty = RecorderMetrics::new();
        assert!(
            finalize_recording_writer(
                mp3_writer,
                empty_path,
                OutputFormat::Mp3,
                0,
                Some(anyhow!("disk full")),
                &metrics_empty,
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
