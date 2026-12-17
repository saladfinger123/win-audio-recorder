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
const MAX_CAPTURE_BUFFER_SAMPLES: usize = CAPTURE_RATE as usize * 2;
pub const WAVEFORM_BARS: usize = 48;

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

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3 单声道 48000 Hz",
            Self::Wav => "WAV 16-bit PCM 单声道 16000 Hz",
        }
    }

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

    pub fn warnings_snapshot(&self) -> Vec<String> {
        self.warnings
            .lock()
            .map(|w| w.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub struct RecordingConfig {
    pub output_device_id: Option<String>,
    pub input_device_id: Option<String>,
    pub include_mic: bool,
    pub format: OutputFormat,
    pub output_override: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct RecordingResult {
    pub path: PathBuf,
    pub duration_secs: f64,
    pub file_size_bytes: u64,
    pub format: OutputFormat,
    pub warnings: Vec<String>,
}

pub struct ActiveRecording {
    stop_flag: Arc<AtomicBool>,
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

        let stop_flag = Arc::new(AtomicBool::new(false));
        let metrics = Arc::new(RecorderMetrics::new());
        let started_at = Instant::now();

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let thread_stop = Arc::clone(&stop_flag);
        let thread_metrics = Arc::clone(&metrics);
        let thread_path = out_path;

        let join_handle = thread::Builder::new()
            .name("war-mixer".into())
            .spawn(move || mixer_loop(config, thread_path, thread_stop, thread_metrics, ready_tx))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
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

fn mixer_loop(
    config: RecordingConfig,
    out_path: PathBuf,
    stop_flag: Arc<AtomicBool>,
    metrics: Arc<RecorderMetrics>,
    ready_tx: std::sync::mpsc::Sender<Result<()>>,
) -> Result<RecordingResult> {
    let mut writer = match AudioWriter::open(&out_path, config.format) {
        Ok(w) => w,
        Err(err) => {
            let _ = ready_tx.send(Err(anyhow!("{err}")));
            return Err(err);
        }
    };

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
        let dev_id = config.output_device_id.clone();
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
                    dev_id,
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
        let dev_id = config.input_device_id.clone();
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
                    dev_id,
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

    let _ = ready_tx.send(Ok(()));

    let start = Instant::now();
    let mut frames_written_48k: u64 = 0;
    let mut sys_chunk = vec![0.0f32; MIX_CHUNK_FRAMES];
    let mut mic_chunk = vec![0.0f32; MIX_CHUNK_FRAMES];
    let mut mixed_chunk = vec![0.0f32; MIX_CHUNK_FRAMES];

    while !stop_flag.load(Ordering::Relaxed) {
        if !sys_alive.load(Ordering::Relaxed) {
            metrics.stopped_unexpectedly.store(true, Ordering::Relaxed);
            metrics.push_warning("系统声音采集流已中断（输出设备可能已切换或拔出）。".to_string());
            stop_flag.store(true, Ordering::Relaxed);
            break;
        }

        let target_frames = (start.elapsed().as_secs_f64() * CAPTURE_RATE as f64) as u64;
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

            metrics.push_waveform(compute_level(&mixed_chunk));
            let bytes = writer.write_mono_48k(&mixed_chunk)?;
            frames_written_48k += MIX_CHUNK_FRAMES as u64;
            metrics
                .frames_written
                .store(frames_written_48k, Ordering::Relaxed);
            metrics.bytes_written.store(bytes, Ordering::Relaxed);
        } else {
            thread::sleep(Duration::from_millis(8));
        }
    }

    // 尽量写入缓冲里已有的末尾数据，保证短录音和收尾段完整
    for _ in 0..10 {
        let sys_avail = sys_buf.lock().map(|b| b.len()).unwrap_or(0);
        if sys_avail < MIX_CHUNK_FRAMES {
            break;
        }
        drain_chunk(&sys_buf, &mut sys_chunk);
        if mic_alive.load(Ordering::Relaxed) {
            drain_chunk(&mic_buf, &mut mic_chunk);
            for i in 0..MIX_CHUNK_FRAMES {
                mixed_chunk[i] = mix_frame(sys_chunk[i], mic_chunk[i]);
            }
        } else {
            mixed_chunk.copy_from_slice(&sys_chunk);
        }
        let bytes = writer.write_mono_48k(&mixed_chunk)?;
        frames_written_48k += MIX_CHUNK_FRAMES as u64;
        metrics
            .frames_written
            .store(frames_written_48k, Ordering::Relaxed);
        metrics.bytes_written.store(bytes, Ordering::Relaxed);
    }

    writer.finish()?;

    let _ = sys_handle.join();
    if let Some(mh) = mic_handle {
        let _ = mh.join();
    }

    let file_size_bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    metrics.bytes_written.store(file_size_bytes, Ordering::Relaxed);

    let duration_secs = frames_written_48k as f64 / CAPTURE_RATE as f64;
    Ok(RecordingResult {
        path: out_path,
        duration_secs,
        file_size_bytes,
        format: config.format,
        warnings: metrics.warnings_snapshot(),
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

#[allow(clippy::too_many_arguments)]
fn capture_loop(
    device_dir: Direction,
    stream_dir: Direction,
    device_id: Option<String>,
    out_buf: Arc<Mutex<VecDeque<f32>>>,
    stop_flag: Arc<AtomicBool>,
    alive_flag: Arc<AtomicBool>,
    metrics: Arc<RecorderMetrics>,
    is_system: bool,
    ready_tx: std::sync::mpsc::Sender<Result<()>>,
) {
    let _ = wasapi::initialize_mta();

    let setup = open_capture_client(device_dir, stream_dir, device_id.as_deref());
    let (audio_client, capture_client, h_event, active_fmt) = match setup {
        Ok(v) => v,
        Err(err) => {
            alive_flag.store(false, Ordering::Relaxed);
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    if let Err(err) = audio_client.start_stream() {
        alive_flag.store(false, Ordering::Relaxed);
        let _ = ready_tx.send(Err(anyhow!("启动音频流失败：{err}")));
        return;
    }

    let _ = ready_tx.send(Ok(()));

    let channels = active_fmt.get_nchannels() as usize;
    let src_rate = active_fmt.get_samplespersec();
    let sample_type = active_fmt.get_subformat().unwrap_or(SampleType::Float);
    let bits_per_sample = active_fmt.get_bitspersample();
    let valid_bits = active_fmt.get_validbitspersample();

    let mut raw_bytes: VecDeque<u8> = VecDeque::with_capacity(65_536);
    let mut smoothed_level = 0.0f32;

    while !stop_flag.load(Ordering::Relaxed) {
        let _ = h_event.wait_for_event(50);
        let mut received_any = false;

        loop {
            match capture_client.get_next_packet_size() {
                Ok(Some(0)) | Ok(None) => break,
                Ok(Some(_)) => {
                    raw_bytes.clear();
                    match capture_client.read_from_device_to_deque(&mut raw_bytes) {
                        Ok(_) if !raw_bytes.is_empty() => {
                            received_any = true;
                            let bytes_slice = raw_bytes.make_contiguous();
                            let interleaved = decode_pcm_to_f32(
                                bytes_slice,
                                sample_type,
                                bits_per_sample,
                                valid_bits,
                            );
                            let mono = to_mono_f32(&interleaved, channels);
                            let mono_48k = if src_rate != CAPTURE_RATE {
                                resample_linear(&mono, src_rate, CAPTURE_RATE)
                            } else {
                                mono
                            };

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
                            if !stop_flag.load(Ordering::Relaxed) {
                                let tag = if is_system { "系统声音" } else { "麦克风" };
                                metrics.push_warning(format!("{tag}采集异常：{err}"));
                            }
                            alive_flag.store(false, Ordering::Relaxed);
                            let _ = audio_client.stop_stream();
                            return;
                        }
                    }
                }
                Err(err) => {
                    if !stop_flag.load(Ordering::Relaxed) {
                        let tag = if is_system { "系统声音" } else { "麦克风" };
                        metrics.push_warning(format!("{tag}采集流中断：{err}"));
                    }
                    alive_flag.store(false, Ordering::Relaxed);
                    let _ = audio_client.stop_stream();
                    return;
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

    let _ = audio_client.stop_stream();
    alive_flag.store(false, Ordering::Relaxed);
}

fn open_capture_client(
    device_dir: Direction,
    stream_dir: Direction,
    device_id: Option<&str>,
) -> Result<(AudioClient, wasapi::AudioCaptureClient, wasapi::Handle, WaveFormat)> {
    let enumerator = DeviceEnumerator::new().context("创建 WASAPI 枚举器失败")?;
    let device = match device_id {
        Some(id) if !id.is_empty() => enumerator
            .get_device(id)
            .or_else(|_| enumerator.get_default_device(device_dir))?,
        _ => enumerator.get_default_device(device_dir)?,
    };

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

/// 线性重采样（仅当设备拒绝 48kHz 自动转换时作为兜底）。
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
}
