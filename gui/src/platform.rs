use anyhow::Result;
use chrono::Local;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Documents, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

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

/// 在指定目录生成不冲突的文件路径（`<prefix>YYYYMMDD_HHMMSS.<ext>`，冲突时自动追加 `_1`、`_2`...）。
fn next_unique_path(dir: &Path, prefix: &str, ext: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ext = ext.trim_start_matches('.');
    let stem = Local::now().format("%Y%m%d_%H%M%S").to_string();

    let mut candidate = dir.join(format!("{prefix}{stem}.{ext}"));
    let mut idx = 1usize;
    while candidate.exists() {
        candidate = dir.join(format!("{prefix}{stem}_{idx}.{ext}"));
        idx += 1;
    }
    Ok(candidate)
}

/// 生成不冲突的下一个输出文件路径（`YYYYMMDD_HHMMSS.<ext>`，冲突时自动追加 `_1`、`_2`...）。
pub fn next_output_path(dir: &Path, ext: &str) -> Result<PathBuf> {
    next_unique_path(dir, "", ext)
}

/// 生成 GUI 录音暂存文件路径（位于系统临时目录下），待用户确认保存后再移入目标目录。
pub fn next_temp_recording_path(ext: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("win-audio-recorder");
    let prefix = format!("pending_{}_", std::process::id());
    next_unique_path(&dir, &prefix, ext)
}

/// 将暂存录音移动到最终路径；跨卷时自动回退为复制后删除源文件，失败时不删除源文件。
pub fn move_file_safe(src: &Path, dst: &Path) -> Result<()> {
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

/// 将秒数格式化为 `HH:MM:SS`。
pub fn format_hms(seconds: f64) -> String {
    let sec = if seconds.is_finite() && seconds > 0.0 {
        seconds as u64
    } else {
        0
    };
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    format!("{h:02}:{m:02}:{s:02}")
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

    pub fn remaining_secs(&mut self, now: Instant) -> Option<f32> {
        let first = self.first_esc_at?;
        let elapsed = now.saturating_duration_since(first).as_secs_f64();
        if elapsed > self.window_secs {
            self.first_esc_at = None;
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
    fn test_temp_recording_path_and_move_file_safe() {
        let src = next_temp_recording_path("mp3").unwrap();
        std::fs::write(&src, b"audio-bytes").unwrap();
        let dst_dir = std::env::temp_dir().join(format!("war_move_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dst_dir);
        let dst = next_output_path(&dst_dir, "mp3").unwrap();

        move_file_safe(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"audio-bytes");
        let _ = std::fs::remove_dir_all(&dst_dir);
    }
}
