use anyhow::{Context as _, Result};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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

/// 在指定目录生成不冲突的文件路径（`<prefix>YYYYMMDD_HHMM<suffix>.<ext>`，冲突时自动追加 `_1`、`_2`...）。
fn next_unique_path(dir: &Path, prefix: &str, suffix: &str, ext: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ext = ext.trim_start_matches('.');
    let stem = local_timestamp_stem();

    let mut candidate = dir.join(format!("{prefix}{stem}{suffix}.{ext}"));
    let mut idx = 1usize;
    while candidate.exists() {
        candidate = dir.join(format!("{prefix}{stem}{suffix}_{idx}.{ext}"));
        idx += 1;
    }
    Ok(candidate)
}

/// 清洗文件名中的会议标签：剔除 Windows 非法路径字符并将空白折叠为下划线。
fn sanitize_filename_tag(raw: &str) -> String {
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
    let clean = tag.map(sanitize_filename_tag).unwrap_or_default();
    if clean.is_empty() {
        next_unique_path(dir, "", "", ext)
    } else {
        next_unique_path(dir, "", &format!("_{clean}"), ext)
    }
}

/// 生成 GUI 录音暂存文件路径（位于系统临时目录下），待用户确认保存后再移入目标目录。
pub fn next_temp_recording_path(ext: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("win-audio-recorder");
    let prefix = format!("pending_{}_", std::process::id());
    next_unique_path(&dir, &prefix, "", ext)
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
        }
    }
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
        if let Some(ver) = self
            .ignored_update_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('\n') && !s.contains('\r'))
        {
            out.push_str(&format!("ignored_update_version={ver}\n"));
        }
        out
    }

    pub fn from_ini(raw: &str) -> Self {
        let mut settings = Self::default();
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
            if key == "ignored_update_version" {
                settings.ignored_update_version = if val.is_empty() {
                    None
                } else {
                    Some(val.trim_start_matches(['v', 'V']).to_string())
                };
                continue;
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
        };
        let parsed = AppSettings::from_ini(&custom.to_ini());
        assert_eq!(parsed, custom);

        // 含 UTF-8 BOM、注释、带 v 前缀版本与无效字段时也能正确解析并回退到默认值
        let partial = AppSettings::from_ini(
            "\u{feff}theme_dark=true\n# comment\nbad_line\nformat_wav=maybe\nignored_update_version=v1.4.2\n",
        );
        assert!(partial.theme_dark);
        assert!(!partial.format_wav);
        assert!(partial.include_mic);
        assert!(partial.meeting_reminder);
        assert_eq!(partial.ignored_update_version.as_deref(), Some("1.4.2"));
    }
}
