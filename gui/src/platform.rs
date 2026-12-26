use anyhow::{Context as _, Result};
use std::fs::OpenOptions;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError, HANDLE,
    LPARAM, POINT, WPARAM,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    FOLDERID_Documents, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GA_ROOT, GetAncestor, GetCursorPos,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, PostMessageW,
    SPI_GETCLIENTAREAANIMATION, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowPos, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW, WM_APP,
    WindowFromPoint,
};
use windows::core::{PCWSTR, w};

pub const TRAY_WINDOW_CLASS_NAME: PCWSTR = w!("WinAudioRecorderTrayMsgWnd");
pub const WM_APP_SHOW_MAIN: u32 = WM_APP + 2;
const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\WinAudioRecorderGuiSingleInstance");
const RUN_REG_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_REG_VALUE: PCWSTR = w!("WinAudioRecorderGUI");

/// 获取当前用户的 Documents 目录（兼容 OneDrive 重定向），失败时回退到 `%USERPROFILE%\Documents`。
pub fn get_documents_dir() -> PathBuf {
    unsafe {
        if let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_Documents, KF_FLAG_DEFAULT, None) {
            let result = pwstr.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(pwstr.0.cast()));
            if let Some(dir) = result
                && !dir.as_os_str().is_empty()
            {
                return dir;
            }
        }
    }

    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(profile).join("Documents");
    }
    PathBuf::from("Documents")
}

/// 默认录音输出目录：`Documents\Recordings`。
pub fn get_recordings_dir() -> PathBuf {
    get_documents_dir().join("Recordings")
}

/// 使用 Win32 原生 `GetLocalTime` 生成 `YYYYMMDD_HHMM` 本地时间戳，避免引入外部日期库。
fn local_timestamp_stem() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}_{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
    )
}

/// 在指定目录生成不冲突的文件路径（`<prefix><stem><suffix>.<ext>`，冲突时自动追加 `_1`、`_2`...）。
fn next_unique_path_with_stem(
    dir: &Path,
    prefix: &str,
    stem: &str,
    suffix: &str,
    ext: &str,
) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ext = ext.trim_start_matches('.');

    let mut candidate = dir.join(format!("{prefix}{stem}{suffix}.{ext}"));
    let mut idx = 1usize;
    while candidate.exists() {
        candidate = dir.join(format!("{prefix}{stem}{suffix}_{idx}.{ext}"));
        idx += 1;
    }
    Ok(candidate)
}

/// 在指定目录生成不冲突的文件路径（`<prefix>YYYYMMDD_HHMM<suffix>.<ext>`，冲突时自动追加 `_1`、`_2`...）。
fn next_unique_path(dir: &Path, prefix: &str, suffix: &str, ext: &str) -> Result<PathBuf> {
    let stem = local_timestamp_stem();
    next_unique_path_with_stem(dir, prefix, &stem, suffix, ext)
}

/// 清洗文件名中的会议标签：剔除 Windows 非法路径字符并将空白折叠为下划线。
pub fn sanitize_filename_tag(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for ch in raw.trim().chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_underscore && !out.is_empty() {
                out.push('_');
                prev_underscore = true;
            }
        } else {
            out.push(ch);
            prev_underscore = ch == '_';
        }
    }
    out.trim_matches('_').to_string()
}

/// 生成不冲突的下一个输出文件路径（`YYYYMMDD_HHMM.<ext>`，冲突时自动追加 `_1`、`_2`...）。
pub fn next_output_path(dir: &Path, ext: &str) -> Result<PathBuf> {
    next_unique_path(dir, "", "", ext)
}

/// 生成带可选会议来源标签的输出文件路径（`YYYYMMDD_HHMM_<tag>.<ext>`，无标签时回退为 `YYYYMMDD_HHMM.<ext>`）。
pub fn next_output_path_with_tag(dir: &Path, tag: Option<&str>, ext: &str) -> Result<PathBuf> {
    let stem = local_timestamp_stem();
    next_output_path_with_stem_and_tag(dir, &stem, tag, ext)
}

/// 使用指定时间戳前缀与可选会议标签生成不冲突的输出路径（供崩溃/退出恢复保留原始录制时间与会议名）。
pub fn next_output_path_with_stem_and_tag(
    dir: &Path,
    stem: &str,
    tag: Option<&str>,
    ext: &str,
) -> Result<PathBuf> {
    let clean_stem = if stem.trim().is_empty() {
        local_timestamp_stem()
    } else {
        stem.trim().to_string()
    };
    let clean_tag = tag.map(sanitize_filename_tag).unwrap_or_default();
    if clean_tag.is_empty() {
        next_unique_path_with_stem(dir, "", &clean_stem, "", ext)
    } else {
        next_unique_path_with_stem(dir, "", &clean_stem, &format!("_{clean_tag}"), ext)
    }
}

/// 录音暂存目录：`%TEMP%\win-audio-recorder`。
pub fn temp_recordings_dir() -> PathBuf {
    std::env::temp_dir().join("win-audio-recorder")
}

/// 生成 GUI 录音暂存文件路径（位于系统临时目录下），可携带会议标签以便崩溃/退出恢复时还原原文件名。
pub fn next_temp_recording_path_with_tag(tag: Option<&str>, ext: &str) -> Result<PathBuf> {
    let dir = temp_recordings_dir();
    std::fs::create_dir_all(&dir)?;
    let ext = ext.trim_start_matches('.');
    let pid = std::process::id();
    let stem = local_timestamp_stem();
    let clean_tag = tag
        .map(sanitize_filename_tag)
        .filter(|s| !s.is_empty())
        // 避免标签内意外出现双下划线干扰解析
        .map(|s| s.replace("__", "_"));

    let mut idx = 0usize;
    loop {
        let name = match (&clean_tag, idx) {
            (None, 0) => format!("pending_{pid}_{stem}.{ext}"),
            (None, n) => format!("pending_{pid}_{stem}_{n}.{ext}"),
            (Some(t), 0) => format!("pending_{pid}_{stem}__{t}.{ext}"),
            (Some(t), n) => format!("pending_{pid}_{stem}_{n}__{t}.{ext}"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return Ok(candidate);
        }
        idx += 1;
    }
}

/// 生成不带标签的 GUI 录音暂存文件路径（位于系统临时目录下）。
#[allow(dead_code)]
pub fn next_temp_recording_path(ext: &str) -> Result<PathBuf> {
    next_temp_recording_path_with_tag(None, ext)
}

/// 从 `pending_*.mp3` / `pending_*.wav` 暂存文件名解析出的元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFileMeta {
    pub pid: Option<u32>,
    pub timestamp_stem: Option<String>,
    pub filename_tag: Option<String>,
    pub is_wav: bool,
}

fn is_timestamp_stem(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 13
        && b[0..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'_'
        && b[9..13].iter().all(u8::is_ascii_digit)
}

/// 解析暂存录音文件名，提取 PID、原始 `YYYYMMDD_HHMM` 时间戳及可选会议标签。
pub fn parse_pending_filename(file_name: &str) -> Option<PendingFileMeta> {
    let path = Path::new(file_name);
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let is_wav = match ext.as_str() {
        "mp3" => false,
        "wav" => true,
        _ => return None,
    };
    let stem = path.file_stem()?.to_str()?;
    let rest = stem
        .strip_prefix("pending_")
        .or_else(|| stem.strip_prefix("PENDING_"))?;

    let (pid, after_pid) = match rest.split_once('_') {
        Some((p, tail)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            (p.parse::<u32>().ok(), tail)
        }
        _ => (None, rest),
    };

    let (timestamp_stem, after_ts) = if after_pid.len() >= 13
        && after_pid.is_char_boundary(13)
        && is_timestamp_stem(&after_pid[..13])
    {
        (Some(after_pid[..13].to_string()), &after_pid[13..])
    } else {
        (None, after_pid)
    };

    let filename_tag = if let Some((_, tag_part)) = after_ts.split_once("__") {
        let clean = sanitize_filename_tag(tag_part);
        if clean.is_empty() { None } else { Some(clean) }
    } else if let Some(tail) = after_ts.strip_prefix('_') {
        if tail.is_empty() || tail.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            // 兼容形如 `pending_123_20261226_0930_Zoom_1.mp3` 的单下划线标签写法
            let trimmed = match tail.rsplit_once('_') {
                Some((head, digits))
                    if !head.is_empty()
                        && !digits.is_empty()
                        && digits.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    head
                }
                _ => tail,
            };
            let clean = sanitize_filename_tag(trimmed);
            if clean.is_empty() { None } else { Some(clean) }
        }
    } else {
        None
    };

    Some(PendingFileMeta {
        pid,
        timestamp_stem,
        filename_tag,
        is_wav,
    })
}

/// 扫描发现的未保存遗留暂存录音条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanRecordingInfo {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub is_wav: bool,
    pub timestamp_stem: Option<String>,
    pub filename_tag: Option<String>,
}

/// 扫描指定临时目录中的非空 `pending_*.mp3` / `pending_*.wav` 遗留录音，严格排除当前会话文件。
pub fn discover_orphan_recordings_in(dir: &Path, exclude: &[&Path]) -> Vec<OrphanRecordingInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let excluded_names: Vec<String> = exclude
        .iter()
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()))
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if exclude.iter().any(|ex| *ex == path.as_path()) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if excluded_names.iter().any(|ex| ex == &name.to_ascii_lowercase()) {
            continue;
        }
        let Some(meta) = parse_pending_filename(name) else {
            continue;
        };
        let Ok(md) = entry.metadata() else {
            continue;
        };
        let size_bytes = md.len();
        let has_audio = if meta.is_wav {
            size_bytes > 44
        } else {
            size_bytes > 0
        };
        if !has_audio {
            continue;
        }
        found.push(OrphanRecordingInfo {
            path,
            size_bytes,
            is_wav: meta.is_wav,
            timestamp_stem: meta.timestamp_stem,
            filename_tag: meta.filename_tag,
        });
    }
    found.sort_by(|a, b| {
        a.timestamp_stem
            .cmp(&b.timestamp_stem)
            .then_with(|| a.path.cmp(&b.path))
    });
    found
}

/// 检查并在必要时修复异常中断 WAV 文件的 RIFF 与 data 块长度字段。
/// 返回 `Ok(true)` 表示已修复，`Ok(false)` 表示头部原本完整无需修改；
/// 若文件不是合法 RIFF/WAVE 或结构异常，返回 `Err` 且不修改原文件任何字节。
pub fn repair_wav_header_if_needed(path: &Path) -> Result<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("无法打开 WAV 文件进行头修复：{}", path.display()))?;
    let file_len = file.metadata()?.len();
    if file_len < 44 {
        anyhow::bail!("WAV 文件不足 44 字节头部");
    }
    if file_len > u32::MAX as u64 {
        anyhow::bail!("WAV 文件超过标准 RIFF 4GB 限制");
    }

    let probe_len = (file_len as usize).min(4096);
    let mut header = vec![0u8; probe_len];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;

    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        anyhow::bail!("不是有效的 RIFF/WAVE 文件");
    }

    let current_riff_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let mut pos: usize = 12;
    let mut block_align: u16 = 0;
    let mut data_chunk: Option<(usize, u32)> = None;

    while pos + 8 <= header.len() {
        let id = &header[pos..pos + 4];
        let sz = u32::from_le_bytes([
            header[pos + 4],
            header[pos + 5],
            header[pos + 6],
            header[pos + 7],
        ]);
        if id == b"fmt " && pos + 8 + 14 <= header.len() {
            block_align = u16::from_le_bytes([header[pos + 20], header[pos + 21]]);
        } else if id == b"data" {
            data_chunk = Some((pos, sz));
            break;
        }
        let step = 8usize
            .saturating_add(sz as usize)
            .saturating_add((sz as usize) & 1);
        if step <= 8 || pos.saturating_add(step) > header.len() {
            break;
        }
        pos += step;
    }

    let Some((data_pos, current_data_size)) = data_chunk else {
        anyhow::bail!("未在 WAV 头部中找到 data 块");
    };
    let data_payload_offset = (data_pos + 8) as u64;
    let raw_data_len = file_len.saturating_sub(data_payload_offset);
    let align = u64::from(block_align.max(1));
    let aligned_data_len = raw_data_len - (raw_data_len % align);
    if aligned_data_len == 0 {
        anyhow::bail!("WAV 文件不含有效 PCM 音频帧");
    }

    let expected_riff_size = (file_len - 8) as u32;
    let expected_data_size = aligned_data_len as u32;
    if current_riff_size == expected_riff_size && current_data_size == expected_data_size {
        return Ok(false);
    }

    file.seek(SeekFrom::Start(4))?;
    file.write_all(&expected_riff_size.to_le_bytes())?;
    file.seek(SeekFrom::Start((data_pos + 4) as u64))?;
    file.write_all(&expected_data_size.to_le_bytes())?;
    file.flush()?;
    Ok(true)
}

static PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

/// 校验目标目录是否存在且可实际写入文件（通过创建并立即删除探针文件验证权限与挂载状态）。
pub fn check_dir_writable(dir: &Path) -> Result<()> {
    if !dir.exists() {
        anyhow::bail!("目录不存在：{}", dir.display());
    }
    if !dir.is_dir() {
        anyhow::bail!("目标路径不是文件夹：{}", dir.display());
    }
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".war_write_probe_{}_{}.tmp", std::process::id(), seq));
    let _file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .with_context(|| format!("无法向目录写入文件：{}", dir.display()))?;
    drop(_file);
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// 在 GUI 子系统 Release 构建下，若 stdout 未被重定向则附加父终端控制台，保证 CLI 参数输出可见。
pub fn attach_parent_console_if_needed() {
    unsafe {
        let has_stdout = GetStdHandle(STD_OUTPUT_HANDLE)
            .is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
        if !has_stdout {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// 将暂存录音移动到最终路径；跨卷时自动回退为复制后删除源文件，失败时不删除源文件，且拒绝覆盖已存在目标。
pub fn move_file_safe(src: &Path, dst: &Path) -> Result<()> {
    if dst.exists() {
        anyhow::bail!("目标文件已存在，已取消移动以避免覆盖：{}", dst.display());
    }
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    if let Err(err) = std::fs::copy(src, dst) {
        let _ = std::fs::remove_file(dst);
        return Err(err.into());
    }
    let _ = std::fs::remove_file(src);
    Ok(())
}

/// 打开资源管理器并选中目标文件。
pub fn open_and_select_file(path: &Path) -> Result<()> {
    let arg = format!("/select,\"{}\"", path.display());
    Command::new("explorer.exe").raw_arg(arg).spawn()?;
    Ok(())
}

/// 打开目标文件夹（若不存在则先创建）。
pub fn open_folder(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    Command::new("explorer.exe").arg(path).spawn()?;
    Ok(())
}

/// 在系统默认浏览器中打开受信任的 HTTPS 链接（仅允许 `https://` 且不含控制字符）。
pub fn open_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") || trimmed.chars().any(|c| c.is_control()) {
        anyhow::bail!("拒绝打开非 HTTPS 或含非法字符的链接：{trimmed}");
    }
    let wide: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let res = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as usize) <= 32 {
            anyhow::bail!("调用系统默认浏览器打开链接失败（代码 {}）", res.0 as usize);
        }
    }
    Ok(())
}

/// 将秒数拆分为 `(HH, MM, SS)` 三段等宽字符串，便于时间码中弱化冒号亮度并兼容百小时录制。
pub fn format_hms_parts(seconds: f64) -> (String, String, String) {
    let sec = if seconds.is_finite() && seconds > 0.0 {
        seconds as u64
    } else {
        0
    };
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    (format!("{h:02}"), format!("{m:02}"), format!("{s:02}"))
}

/// 将秒数格式化为 `HH:MM:SS`。
pub fn format_hms(seconds: f64) -> String {
    let (h, m, s) = format_hms_parts(seconds);
    format!("{h}:{m}:{s}")
}

/// 查询 Windows 辅助功能「关闭动画效果」系统偏好设置。
pub fn is_system_reduce_motion_enabled() -> bool {
    let mut client_animations_enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut client_animations_enabled as *mut i32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    ok && client_animations_enabled == 0
}

/// 切换鼠标指针下方且属于当前进程的顶级窗口置顶状态（用于迷你录音控制条的置顶开关）。
pub fn set_window_under_cursor_topmost(topmost: bool) -> bool {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        let hit = WindowFromPoint(pt);
        if hit.is_invalid() {
            return false;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let target = if root.is_invalid() { hit } else { root };
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(target, Some(&mut pid));
        if pid != std::process::id() {
            return false;
        }
        let insert_after = if topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        SetWindowPos(
            target,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .is_ok()
    }
}

/// 将字节数格式化为人类可读大小（B / KB / MB）。
pub fn format_size(num_bytes: u64) -> String {
    if num_bytes < 1024 {
        return format!("{num_bytes} B");
    }
    if num_bytes < 1024 * 1024 {
        return format!("{:.1} KB", num_bytes as f64 / 1024.0);
    }
    format!("{:.2} MB", num_bytes as f64 / (1024.0 * 1024.0))
}

/// 2 秒窗口内连按两次 Esc 停止录音的防误触状态机。
#[derive(Debug, Clone)]
pub struct DoubleEscDetector {
    window_secs: f64,
    first_esc_at: Option<Instant>,
}

impl DoubleEscDetector {
    pub fn new(window_secs: f64) -> Self {
        Self {
            window_secs,
            first_esc_at: None,
        }
    }

    pub fn is_armed(&mut self, now: Instant) -> bool {
        let Some(first) = self.first_esc_at else {
            return false;
        };
        if now.saturating_duration_since(first).as_secs_f64() > self.window_secs {
            self.first_esc_at = None;
            return false;
        }
        true
    }

    pub fn remaining_secs(&self, now: Instant) -> Option<f32> {
        let first = self.first_esc_at?;
        let elapsed = now.saturating_duration_since(first).as_secs_f64();
        if elapsed > self.window_secs {
            return None;
        }
        Some((self.window_secs - elapsed).max(0.0) as f32)
    }

    /// 喂入一次 Esc 按键事件；返回 `true` 表示在窗口内完成二次确认。
    pub fn feed_esc(&mut self, now: Instant) -> bool {
        if self.is_armed(now) {
            self.first_esc_at = None;
            return true;
        }
        self.first_esc_at = Some(now);
        false
    }

    pub fn reset(&mut self) {
        self.first_esc_at = None;
    }
}

pub const DISCARD_CONFIRM_MIN_SECS: f64 = 30.0;
pub const DISCARD_CONFIRM_WINDOW_SECS: f64 = 3.0;
pub const ORPHAN_DISCARD_CONFIRM_WINDOW_SECS: f64 = 5.0;

/// 危险删除操作二次确认状态机：
/// - 常规待保存录音：>= 30 秒时首次点击进入 3 秒预备态，二次点击才真正删除；< 30 秒保持单次点击。
/// - 遗留录音恢复条：固定要求二次点击确认。
#[derive(Debug, Clone)]
pub struct DiscardArmGuard {
    window_secs: f64,
    armed_at: Option<Instant>,
}

impl DiscardArmGuard {
    pub fn new(window_secs: f64) -> Self {
        Self {
            window_secs,
            armed_at: None,
        }
    }

    pub fn requires_confirm_for_duration(duration_secs: f64) -> bool {
        !duration_secs.is_finite() || duration_secs >= DISCARD_CONFIRM_MIN_SECS
    }

    /// 未知时长（`None`）或 ≥ 30 秒录音一律要求二次确认，防止异常封包回落时单点误删。
    pub fn requires_confirm_for_recording(duration_secs: Option<f64>) -> bool {
        match duration_secs {
            None => true,
            Some(secs) => Self::requires_confirm_for_duration(secs),
        }
    }

    pub fn is_armed(&mut self, now: Instant) -> bool {
        let Some(at) = self.armed_at else {
            return false;
        };
        if now.saturating_duration_since(at).as_secs_f64() > self.window_secs {
            self.armed_at = None;
            return false;
        }
        true
    }

    pub fn is_armed_readonly(&self, now: Instant) -> bool {
        self.armed_at
            .is_some_and(|at| now.saturating_duration_since(at).as_secs_f64() <= self.window_secs)
    }

    /// 处理一次删除点击；返回 `true` 表示允许执行删除，`false` 表示已进入二次确认态。
    pub fn click_with_requirement(&mut self, require_confirm: bool, now: Instant) -> bool {
        if !require_confirm {
            self.armed_at = None;
            return true;
        }
        if self.is_armed(now) {
            self.armed_at = None;
            return true;
        }
        self.armed_at = Some(now);
        false
    }

    #[cfg(test)]
    pub fn click_for_duration(&mut self, duration_secs: f64, now: Instant) -> bool {
        self.click_with_requirement(Self::requires_confirm_for_duration(duration_secs), now)
    }

    pub fn click_for_recording(&mut self, duration_secs: Option<f64>, now: Instant) -> bool {
        self.click_with_requirement(Self::requires_confirm_for_recording(duration_secs), now)
    }

    pub fn reset(&mut self) {
        self.armed_at = None;
    }
}

/// 逻辑像素矩形（供迷你控制条位置恢复与多屏边界钳制纯函数使用）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    fn contains_point(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }

    fn dist_sq_to_point(&self, px: f32, py: f32) -> f32 {
        let cx = px.clamp(self.x, self.x + self.width);
        let cy = py.clamp(self.y, self.y + self.height);
        let dx = px - cx;
        let dy = py - cy;
        dx * dx + dy * dy
    }
}

/// 根据已保存坐标与当前显示器工作区列表计算迷你控制条打开位置；
/// 无保存记录时置于主屏右上角，有记录时选择包含或最近的显示器并钳制在可见区域内。
pub fn resolve_compact_origin(
    saved: Option<(i32, i32)>,
    window_size: (f32, f32),
    displays: &[RectF],
    primary: RectF,
    margin: f32,
) -> (f32, f32) {
    let (w, h) = window_size;
    let Some((sx, sy)) = saved else {
        let x = (primary.x + primary.width - w - margin).max(primary.x);
        let y = primary.y + margin;
        return (x, y);
    };

    let sx = sx as f32;
    let sy = sy as f32;
    let center_x = sx + w * 0.5;
    let center_y = sy + h * 0.5;

    let target = displays
        .iter()
        .copied()
        .find(|d| d.contains_point(center_x, center_y))
        .or_else(|| {
            displays.iter().copied().min_by(|a, b| {
                a.dist_sq_to_point(center_x, center_y)
                    .total_cmp(&b.dist_sq_to_point(center_x, center_y))
            })
        })
        .unwrap_or(primary);

    let max_x = (target.x + target.width - w).max(target.x);
    let max_y = (target.y + target.height - h).max(target.y);
    (sx.clamp(target.x, max_x), sy.clamp(target.y, max_y))
}

// ============================================================================
// 单实例互斥与唤醒
// ============================================================================

/// 持有进程级命名互斥锁；程序退出时自动释放。
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// 带可选等待重试的单实例锁获取（供自更新重启的新进程等待旧进程释放互斥锁；常规启动传 `Duration::ZERO`）。
pub fn acquire_single_instance_with_retry(
    wake_existing: bool,
    retry_timeout: Duration,
) -> Result<Option<SingleInstanceGuard>> {
    let deadline = Instant::now() + retry_timeout;
    unsafe {
        loop {
            let handle = CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX)
                .context("创建单实例互斥锁失败")?;
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return Ok(Some(SingleInstanceGuard { handle }));
            }
            let _ = CloseHandle(handle);
            if Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            if wake_existing
                && let Ok(hwnd) = FindWindowW(TRAY_WINDOW_CLASS_NAME, PCWSTR::null())
                && !hwnd.is_invalid()
            {
                let mut owner_pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
                if owner_pid != 0 {
                    let _ = AllowSetForegroundWindow(owner_pid);
                }
                let _ = PostMessageW(Some(hwnd), WM_APP_SHOW_MAIN, WPARAM(0), LPARAM(0));
            }
            return Ok(None);
        }
    }
}

// ============================================================================
// 轻量零依赖用户配置持久化（%APPDATA%\win-audio-recorder\settings.ini）
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSettings {
    pub theme_dark: bool,
    pub format_wav: bool,
    pub include_mic: bool,
    pub meeting_reminder: bool,
    pub close_to_tray: bool,
    pub ignored_update_version: Option<String>,
    pub preferred_output_id: Option<String>,
    pub preferred_input_id: Option<String>,
    pub compact_pos: Option<(i32, i32)>,
    pub save_dir: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme_dark: false,
            format_wav: false,
            include_mic: true,
            meeting_reminder: true,
            close_to_tray: true,
            ignored_update_version: None,
            preferred_output_id: None,
            preferred_input_id: None,
            compact_pos: None,
            save_dir: None,
        }
    }
}

fn sanitize_ini_value(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\n') && !s.contains('\r'))
}

impl AppSettings {
    pub fn to_ini(&self) -> String {
        let mut out = format!(
            "theme_dark={}\nformat_wav={}\ninclude_mic={}\nmeeting_reminder={}\nclose_to_tray={}\n",
            self.theme_dark,
            self.format_wav,
            self.include_mic,
            self.meeting_reminder,
            self.close_to_tray,
        );
        if let Some(ver) = sanitize_ini_value(self.ignored_update_version.as_deref()) {
            out.push_str(&format!("ignored_update_version={ver}\n"));
        }
        if let Some(id) = sanitize_ini_value(self.preferred_output_id.as_deref()) {
            out.push_str(&format!("preferred_output_id={id}\n"));
        }
        if let Some(id) = sanitize_ini_value(self.preferred_input_id.as_deref()) {
            out.push_str(&format!("preferred_input_id={id}\n"));
        }
        if let Some((x, y)) = self.compact_pos {
            out.push_str(&format!("compact_x={x}\ncompact_y={y}\n"));
        }
        if let Some(dir) = sanitize_ini_value(self.save_dir.as_deref()) {
            out.push_str(&format!("save_dir={dir}\n"));
        }
        out
    }

    pub fn from_ini(raw: &str) -> Self {
        let mut settings = Self::default();
        let mut compact_x: Option<i32> = None;
        let mut compact_y: Option<i32> = None;
        for line in raw.trim_start_matches('\u{feff}').lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "ignored_update_version" => {
                    settings.ignored_update_version = if val.is_empty() {
                        None
                    } else {
                        Some(val.trim_start_matches(['v', 'V']).to_string())
                    };
                    continue;
                }
                "preferred_output_id" => {
                    settings.preferred_output_id = if val.is_empty() {
                        None
                    } else {
                        Some(val.to_string())
                    };
                    continue;
                }
                "preferred_input_id" => {
                    settings.preferred_input_id = if val.is_empty() {
                        None
                    } else {
                        Some(val.to_string())
                    };
                    continue;
                }
                "save_dir" => {
                    settings.save_dir = if val.is_empty() {
                        None
                    } else {
                        Some(val.to_string())
                    };
                    continue;
                }
                "compact_x" => {
                    compact_x = val.parse::<i32>().ok();
                    continue;
                }
                "compact_y" => {
                    compact_y = val.parse::<i32>().ok();
                    continue;
                }
                _ => {}
            }
            let parsed = match val {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => continue,
            };
            match key {
                "theme_dark" => settings.theme_dark = parsed,
                "format_wav" => settings.format_wav = parsed,
                "include_mic" => settings.include_mic = parsed,
                "meeting_reminder" => settings.meeting_reminder = parsed,
                "close_to_tray" => settings.close_to_tray = parsed,
                _ => {}
            }
        }
        if let (Some(x), Some(y)) = (compact_x, compact_y) {
            settings.compact_pos = Some((x, y));
        }
        settings
    }
}

fn settings_file_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("win-audio-recorder").join("settings.ini")
}

pub fn load_settings() -> AppSettings {
    let path = settings_file_path();
    std::fs::read_to_string(&path)
        .map(|raw| AppSettings::from_ini(&raw))
        .unwrap_or_default()
}

pub fn save_settings(settings: &AppSettings) {
    let path = settings_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, settings.to_ini());
}

// ============================================================================
// Windows 开机自启动（HKCU\...\Run，默认关闭，带 --minimized 静默启动到托盘）
// ============================================================================

fn expected_startup_command() -> Result<String> {
    let exe = std::env::current_exe().context("获取当前可执行文件路径失败")?;
    Ok(format!("\"{}\" --minimized", exe.display()))
}

pub fn is_startup_enabled() -> bool {
    let Ok(expected) = expected_startup_command() else {
        return false;
    };
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_REG_SUBKEY,
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let mut size_bytes: u32 = 0;
        let query_len_ok = RegQueryValueExW(
            hkey,
            RUN_REG_VALUE,
            None,
            None,
            None,
            Some(&mut size_bytes),
        ) == ERROR_SUCCESS
            && size_bytes >= 2;
        let matches = if query_len_ok {
            let mut wide = vec![0u16; (size_bytes as usize).div_ceil(2)];
            let mut actual_bytes = (wide.len() * 2) as u32;
            if RegQueryValueExW(
                hkey,
                RUN_REG_VALUE,
                None,
                None,
                Some(wide.as_mut_ptr() as *mut u8),
                Some(&mut actual_bytes),
            ) == ERROR_SUCCESS
            {
                let u16_len = (actual_bytes as usize / 2).min(wide.len());
                let raw = String::from_utf16_lossy(&wide[..u16_len]);
                raw.trim_end_matches('\0').eq_ignore_ascii_case(&expected)
            } else {
                false
            }
        } else {
            false
        };
        let _ = RegCloseKey(hkey);
        matches
    }
}

pub fn set_startup_enabled(enabled: bool) -> Result<()> {
    unsafe {
        let mut hkey = HKEY::default();
        let open_err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_REG_SUBKEY,
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        );
        if open_err != ERROR_SUCCESS {
            return Err(anyhow::anyhow!(
                "无法打开 Windows 自启动注册表项（错误码 {}）",
                open_err.0
            ));
        }

        let res = if enabled {
            let cmd = expected_startup_command()?;
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let err = RegSetValueExW(hkey, RUN_REG_VALUE, Some(0), REG_SZ, Some(bytes));
            if err == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(anyhow::anyhow!("写入开机自启项失败（错误码 {}）", err.0))
            }
        } else {
            let err = RegDeleteValueW(hkey, RUN_REG_VALUE);
            if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(anyhow::anyhow!("移除开机自启项失败（错误码 {}）", err.0))
            }
        };

        let _ = RegCloseKey(hkey);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_double_esc_detector() {
        let base = Instant::now();
        let mut det = DoubleEscDetector::new(2.0);
        assert!(!det.is_armed(base));
        assert!(!det.feed_esc(base));
        assert!(det.is_armed(base + Duration::from_millis(1200)));
        assert!(det.remaining_secs(base + Duration::from_millis(1200)).is_some());
        assert!(det.feed_esc(base + Duration::from_millis(1500)));
        assert!(!det.is_armed(base + Duration::from_millis(1600)));

        // 超时后需要重新连按两次
        let t2 = base + Duration::from_secs(5);
        assert!(!det.feed_esc(t2));
        assert!(!det.is_armed(t2 + Duration::from_millis(2100)));
        assert!(!det.feed_esc(t2 + Duration::from_millis(2100)));
        assert!(det.feed_esc(t2 + Duration::from_millis(2900)));
    }

    #[test]
    fn test_format_hms_and_size() {
        assert_eq!(format_hms(-1.0), "00:00:00");
        assert_eq!(format_hms(65.9), "00:01:05");
        assert_eq!(format_hms(3661.0), "01:01:01");
        assert_eq!(
            format_hms_parts(366_105.0),
            ("101".to_string(), "41".to_string(), "45".to_string())
        );

        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.00 MB");
    }

    #[test]
    fn test_get_recordings_dir() {
        let dir = get_recordings_dir();
        assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some("Recordings"));
    }

    #[test]
    fn test_next_output_path_collision() {
        let tmp = std::env::temp_dir().join(format!("war_gui_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let p1 = next_output_path(&tmp, "mp3").unwrap();
        std::fs::write(&p1, b"x").unwrap();
        let p2 = next_output_path(&tmp, ".mp3").unwrap();
        assert_ne!(p1, p2);
        assert_eq!(p2.extension().and_then(|s| s.to_str()), Some("mp3"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_next_output_path_with_meeting_tag_and_sanitization() {
        let tmp = std::env::temp_dir().join(format!("war_tag_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        let p_zoom = next_output_path_with_tag(&tmp, Some("Zoom"), "mp3").unwrap();
        let name_zoom = p_zoom.file_name().unwrap().to_str().unwrap();
        assert!(name_zoom.ends_with("_Zoom.mp3"), "got {name_zoom}");

        std::fs::write(&p_zoom, b"1").unwrap();
        let p_zoom_dup = next_output_path_with_tag(&tmp, Some("Zoom"), "mp3").unwrap();
        let name_dup = p_zoom_dup.file_name().unwrap().to_str().unwrap();
        assert!(name_dup.ends_with("_Zoom_1.mp3"), "got {name_dup}");

        let p_cn = next_output_path_with_tag(&tmp, Some("腾讯会议"), "wav").unwrap();
        let name_cn = p_cn.file_name().unwrap().to_str().unwrap();
        assert!(name_cn.ends_with("_腾讯会议.wav"), "got {name_cn}");

        let p_dirty = next_output_path_with_tag(&tmp, Some("Teams: /Call*? "), "mp3").unwrap();
        let name_dirty = p_dirty.file_name().unwrap().to_str().unwrap();
        assert!(name_dirty.ends_with("_Teams_Call.mp3"), "got {name_dirty}");

        let p_none = next_output_path_with_tag(&tmp, None, "mp3").unwrap();
        let name_none = p_none.file_name().unwrap().to_str().unwrap();
        assert_eq!(name_none.len(), "YYYYMMDD_HHMM.mp3".len());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_temp_recording_path_and_move_file_safe() {
        let src = next_temp_recording_path("mp3").unwrap();
        std::fs::write(&src, b"audio-bytes").unwrap();
        let dst_dir = std::env::temp_dir().join(format!("war_move_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dst_dir);
        let dst = next_output_path(&dst_dir, "mp3").unwrap();

        move_file_safe(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"audio-bytes");

        // 目标文件已存在时拒绝覆盖，且保留源文件不丢失
        let src2 = next_temp_recording_path("mp3").unwrap();
        std::fs::write(&src2, b"new-bytes").unwrap();
        assert!(move_file_safe(&src2, &dst).is_err());
        assert!(src2.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"audio-bytes");
        let _ = std::fs::remove_file(&src2);

        let _ = std::fs::remove_dir_all(&dst_dir);
    }

    #[test]
    fn test_app_settings_ini_roundtrip_and_resilience() {
        let custom = AppSettings {
            theme_dark: true,
            format_wav: true,
            include_mic: false,
            meeting_reminder: false,
            close_to_tray: true,
            ignored_update_version: Some("1.3.0".to_string()),
            preferred_output_id: Some("{0.0.0.00000000}.{11111111-2222-3333-4444-555555555555}".to_string()),
            preferred_input_id: Some("{0.0.1.00000000}.{aaaa-bbbb}".to_string()),
            compact_pos: Some((1480, 42)),
            save_dir: Some("D:\\会议 录音\\a=b\\归档".to_string()),
        };
        let parsed = AppSettings::from_ini(&custom.to_ini());
        assert_eq!(parsed, custom);

        // 旧版本 settings.ini（不含新字段）与含 BOM/注释/非法字段时兼容回退
        let old_v130 = "\u{feff}theme_dark=true\n# comment\nbad_line\nformat_wav=maybe\nignored_update_version=v1.4.2\n";
        let partial = AppSettings::from_ini(old_v130);
        assert!(partial.theme_dark);
        assert!(!partial.format_wav);
        assert!(partial.include_mic);
        assert!(partial.meeting_reminder);
        assert_eq!(partial.ignored_update_version.as_deref(), Some("1.4.2"));
        assert_eq!(partial.preferred_output_id, None);
        assert_eq!(partial.preferred_input_id, None);
        assert_eq!(partial.compact_pos, None);
        assert_eq!(partial.save_dir, None);

        // 空值 save_dir 等同于默认目录
        let empty_dir = AppSettings::from_ini("save_dir=   \ncompact_x=100\n");
        assert_eq!(empty_dir.save_dir, None);
        assert_eq!(empty_dir.compact_pos, None);
    }

    #[test]
    fn test_pending_filename_parse_and_orphan_discovery() {
        let m1 = parse_pending_filename("pending_1234_20261226_0930.mp3").unwrap();
        assert_eq!(m1.pid, Some(1234));
        assert_eq!(m1.timestamp_stem.as_deref(), Some("20261226_0930"));
        assert_eq!(m1.filename_tag, None);
        assert!(!m1.is_wav);

        let m2 = parse_pending_filename("pending_5678_20261226_1015_2__腾讯会议.wav").unwrap();
        assert_eq!(m2.pid, Some(5678));
        assert_eq!(m2.timestamp_stem.as_deref(), Some("20261226_1015"));
        assert_eq!(m2.filename_tag.as_deref(), Some("腾讯会议"));
        assert!(m2.is_wav);

        let m3 = parse_pending_filename("pending_999_20261226_1100_Zoom_1.mp3").unwrap();
        assert_eq!(m3.timestamp_stem.as_deref(), Some("20261226_1100"));
        assert_eq!(m3.filename_tag.as_deref(), Some("Zoom"));

        assert!(parse_pending_filename("update_1.4.0.exe.part").is_none());
        assert!(parse_pending_filename("20261226_0930.mp3").is_none());

        let tmp = std::env::temp_dir().join(format!("war_orphan_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let good_mp3 = tmp.join("pending_100_20261226_0815__Teams.mp3");
        let empty_mp3 = tmp.join("pending_101_20261226_0816.mp3");
        let header_only_wav = tmp.join("pending_102_20261226_0817.wav");
        let good_wav = tmp.join("pending_103_20261226_0818.wav");
        let current_mp3 = tmp.join("pending_104_20261226_0819.mp3");
        let other_file = tmp.join("last-crash.log");

        std::fs::write(&good_mp3, b"mp3data").unwrap();
        std::fs::write(&empty_mp3, b"").unwrap();
        std::fs::write(&header_only_wav, vec![0u8; 44]).unwrap();
        std::fs::write(&good_wav, vec![1u8; 100]).unwrap();
        std::fs::write(&current_mp3, b"active").unwrap();
        std::fs::write(&other_file, b"log").unwrap();

        let orphans = discover_orphan_recordings_in(&tmp, &[current_mp3.as_path()]);
        assert_eq!(orphans.len(), 2);
        assert_eq!(orphans[0].path, good_mp3);
        assert_eq!(orphans[0].timestamp_stem.as_deref(), Some("20261226_0815"));
        assert_eq!(orphans[0].filename_tag.as_deref(), Some("Teams"));
        assert_eq!(orphans[1].path, good_wav);
        assert!(orphans[1].is_wav);

        // 用原始时间戳和会议标签还原保存文件名
        let dst_dir = tmp.join("out");
        let recovered = next_output_path_with_stem_and_tag(
            &dst_dir,
            orphans[0].timestamp_stem.as_deref().unwrap(),
            orphans[0].filename_tag.as_deref(),
            "mp3",
        )
        .unwrap();
        assert_eq!(
            recovered.file_name().unwrap().to_str().unwrap(),
            "20261226_0815_Teams.mp3"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_repair_wav_header_and_preserve_corrupt_original() {
        let tmp = std::env::temp_dir().join(format!("war_wav_repair_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // 构造一个被强杀中断（RIFF/data 长度为 0）且含 1600 采样 PCM 的 WAV 文件
        let wav_path = tmp.join("interrupted.wav");
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::create(&wav_path, spec).unwrap();
            for i in 0..1600i16 {
                writer.write_sample((i % 200) * 50).unwrap();
            }
            writer.flush().unwrap();
            // 故意不 finalize：通过直接把 RIFF 与 data 长度清零模拟进程强杀
            drop(writer);
            let mut f = OpenOptions::new().read(true).write(true).open(&wav_path).unwrap();
            f.seek(SeekFrom::Start(4)).unwrap();
            f.write_all(&0u32.to_le_bytes()).unwrap();
            f.seek(SeekFrom::Start(40)).unwrap();
            f.write_all(&0u32.to_le_bytes()).unwrap();
            f.flush().unwrap();
        }

        assert!(repair_wav_header_if_needed(&wav_path).unwrap());
        // 再次调用应判定头部已完整，无需重写
        assert!(!repair_wav_header_if_needed(&wav_path).unwrap());

        let mut reader = hound::WavReader::open(&wav_path).unwrap();
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(samples.len(), 1600);

        // 非 WAV 文件修复失败但原字节必须毫发无损
        let bad_path = tmp.join("not_a_wav.wav");
        let original = b"NOT_RIFF_HEADER_0123456789_0123456789_0123456789_0123456789";
        std::fs::write(&bad_path, original).unwrap();
        assert!(repair_wav_header_if_needed(&bad_path).is_err());
        assert_eq!(std::fs::read(&bad_path).unwrap(), original);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_discard_arm_guard() {
        let base = Instant::now();
        let mut guard = DiscardArmGuard::new(DISCARD_CONFIRM_WINDOW_SECS);

        // 短于 30 秒：单次点击直接允许删除
        assert!(!DiscardArmGuard::requires_confirm_for_duration(29.9));
        assert!(guard.click_for_duration(29.9, base));
        assert!(!guard.is_armed(base));

        // 30 秒及以上：首次点击进入 3 秒预备态，二次点击才删除
        assert!(DiscardArmGuard::requires_confirm_for_duration(30.0));
        assert!(!guard.click_for_duration(30.0, base));
        assert!(guard.is_armed(base + Duration::from_secs(2)));
        assert!(guard.click_for_duration(30.0, base + Duration::from_millis(2500)));
        assert!(!guard.is_armed(base + Duration::from_millis(2600)));

        // 超出 3 秒窗口后需重新点击两次
        let t2 = base + Duration::from_secs(10);
        assert!(!guard.click_for_duration(120.0, t2));
        assert!(!guard.is_armed(t2 + Duration::from_millis(3100)));
        assert!(!guard.click_for_duration(120.0, t2 + Duration::from_millis(3100)));
        assert!(guard.click_for_duration(120.0, t2 + Duration::from_millis(4500)));

        // 未知时长（如停录异常回落）与非有限时长必须要求二次确认
        let t3 = base + Duration::from_secs(20);
        assert!(DiscardArmGuard::requires_confirm_for_recording(None));
        assert!(DiscardArmGuard::requires_confirm_for_recording(Some(f64::NAN)));
        assert!(!DiscardArmGuard::requires_confirm_for_recording(Some(10.0)));
        assert!(!guard.click_for_recording(None, t3));
        assert!(guard.is_armed(t3 + Duration::from_secs(1)));
        assert!(guard.click_for_recording(None, t3 + Duration::from_secs(2)));
    }

    #[test]
    fn test_resolve_compact_origin_clamping() {
        let primary = RectF {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1040.0,
        };
        let secondary = RectF {
            x: 1920.0,
            y: 0.0,
            width: 1440.0,
            height: 860.0,
        };
        let win = (344.0, 76.0);

        // 无保存位置：默认主屏右上角
        assert_eq!(
            resolve_compact_origin(None, win, &[primary, secondary], primary, 20.0),
            (1556.0, 20.0)
        );
        // 合法位置位于副屏：原样恢复
        assert_eq!(
            resolve_compact_origin(Some((2100, 120)), win, &[primary, secondary], primary, 20.0),
            (2100.0, 120.0)
        );
        // 拔掉副屏后：钳制回主屏可见区域右边界
        assert_eq!(
            resolve_compact_origin(Some((2100, 120)), win, &[primary], primary, 20.0),
            (1576.0, 120.0)
        );
        // 负坐标越界：钳制到左上角
        assert_eq!(
            resolve_compact_origin(Some((-500, -100)), win, &[primary], primary, 20.0),
            (0.0, 0.0)
        );
    }

    #[test]
    fn test_check_dir_writable() {
        let tmp = std::env::temp_dir().join(format!("war_dir_check_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(check_dir_writable(&tmp).is_err());
        std::fs::create_dir_all(&tmp).unwrap();
        assert!(check_dir_writable(&tmp).is_ok());
        // 验证探针文件已被清理
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
