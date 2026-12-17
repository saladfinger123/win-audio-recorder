use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, EDataFlow, IAudioSessionControl2,
    IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, Interface, PWSTR};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const DEBOUNCE_CONSECUTIVE_HITS: u8 = 2;
const RESET_GRACE_PERIOD: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingEvent {
    pub app_id: &'static str,
    pub app_name: &'static str,
    pub file_tag: &'static str,
}

/// 后台 WASAPI 会议监测线程句柄。
pub struct MeetingWatcherHandle {
    stop_flag: Arc<AtomicBool>,
    enabled_flag: Arc<AtomicBool>,
    suppressed_flag: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MeetingWatcherHandle {
    pub fn spawn(
        initially_enabled: bool,
        initially_suppressed: bool,
        tx: Sender<MeetingEvent>,
    ) -> std::io::Result<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let enabled_flag = Arc::new(AtomicBool::new(initially_enabled));
        let suppressed_flag = Arc::new(AtomicBool::new(initially_suppressed));

        let t_stop = Arc::clone(&stop_flag);
        let t_enabled = Arc::clone(&enabled_flag);
        let t_suppressed = Arc::clone(&suppressed_flag);

        let thread = thread::Builder::new()
            .name("war-meeting-watch".into())
            .spawn(move || watcher_thread_main(t_stop, t_enabled, t_suppressed, tx))?;

        Ok(Self {
            stop_flag,
            enabled_flag,
            suppressed_flag,
            thread: Some(thread),
        })
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled_flag.store(enabled, Ordering::Relaxed);
    }

    pub fn set_suppressed(&self, suppressed: bool) {
        self.suppressed_flag.store(suppressed, Ordering::Relaxed);
    }

    pub fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MeetingWatcherHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ============================================================================
// 会议应用识别规则与防抖/冷却状态机（纯 Rust，完整覆盖单元测试）
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct AppRule {
    app_id: &'static str,
    app_name: &'static str,
    file_tag: &'static str,
    exe_names: &'static [&'static str],
    allow_render_window_fallback: bool,
    meeting_window_keywords: &'static [&'static str],
}

const DEDICATED_MEETING_RULES: &[AppRule] = &[
    AppRule {
        app_id: "zoom",
        app_name: "Zoom",
        file_tag: "Zoom",
        exe_names: &["zoom.exe", "cpthost.exe"],
        allow_render_window_fallback: true,
        meeting_window_keywords: &["zoom meeting", "zoom 会议", "zoom webinar"],
    },
    AppRule {
        app_id: "teams",
        app_name: "Microsoft Teams",
        file_tag: "Teams",
        exe_names: &["ms-teams.exe", "teams.exe"],
        allow_render_window_fallback: true,
        meeting_window_keywords: &["meeting", "会议", "call with", "通话"],
    },
    AppRule {
        app_id: "wemeet",
        app_name: "腾讯会议",
        file_tag: "腾讯会议",
        exe_names: &["wemeetapp.exe", "voovmeeting.exe"],
        allow_render_window_fallback: true,
        meeting_window_keywords: &["腾讯会议", "voov meeting", "会议号"],
    },
    AppRule {
        app_id: "feishu",
        app_name: "飞书会议",
        file_tag: "飞书会议",
        exe_names: &["feishu.exe", "lark.exe"],
        allow_render_window_fallback: false,
        meeting_window_keywords: &[],
    },
    AppRule {
        app_id: "dingtalk",
        app_name: "钉钉会议",
        file_tag: "钉钉会议",
        exe_names: &["dingtalk.exe"],
        allow_render_window_fallback: false,
        meeting_window_keywords: &[],
    },
    AppRule {
        app_id: "wxwork",
        app_name: "企业微信会议",
        file_tag: "企业微信",
        exe_names: &["wxwork.exe"],
        allow_render_window_fallback: false,
        meeting_window_keywords: &[],
    },
    AppRule {
        app_id: "webex",
        app_name: "Cisco Webex",
        file_tag: "Webex",
        exe_names: &["ciscocollabhost.exe", "atmgr.exe", "webexmta.exe"],
        allow_render_window_fallback: true,
        meeting_window_keywords: &["webex", "meeting"],
    },
    AppRule {
        app_id: "slack",
        app_name: "Slack Huddle",
        file_tag: "Slack",
        exe_names: &["slack.exe"],
        allow_render_window_fallback: false,
        meeting_window_keywords: &[],
    },
    AppRule {
        app_id: "discord",
        app_name: "Discord 语音",
        file_tag: "Discord",
        exe_names: &["discord.exe"],
        allow_render_window_fallback: false,
        meeting_window_keywords: &[],
    },
];

const BROWSER_EXES: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "arc.exe",
];

const BROWSER_MEETING_TITLE_KEYWORDS: &[(&str, &str, &str)] = &[
    ("google meet", "Google Meet", "GoogleMeet"),
    ("meet - ", "Google Meet", "GoogleMeet"),
    ("microsoft teams", "Teams 网页会议", "Teams"),
    ("zoom meeting", "Zoom 网页会议", "Zoom"),
    ("zoom workplace", "Zoom 网页会议", "Zoom"),
    ("腾讯会议", "腾讯会议网页版", "腾讯会议"),
    ("voov", "VooV 网页会议", "VooV"),
    ("飞书会议", "飞书网页会议", "飞书会议"),
    ("lark meeting", "Lark 网页会议", "Lark"),
    ("webex", "Webex 网页会议", "Webex"),
    ("huddle", "Slack Huddle", "Slack"),
];

#[derive(Debug, Clone)]
struct VisibleWindowInfo {
    pid: u32,
    exe_lower: Option<String>,
    title_lower: String,
}

fn match_capture_process(
    exe_lower: &str,
    windows: &[VisibleWindowInfo],
) -> Option<MeetingEvent> {
    for rule in DEDICATED_MEETING_RULES {
        if rule.exe_names.contains(&exe_lower) {
            return Some(MeetingEvent {
                app_id: rule.app_id,
                app_name: rule.app_name,
                file_tag: rule.file_tag,
            });
        }
    }

    if BROWSER_EXES.contains(&exe_lower) {
        for win in windows {
            // 仅校验属于同一浏览器的可见窗口，避免其他无关软件窗口标题导致误报
            if win.exe_lower.as_deref() != Some(exe_lower) {
                continue;
            }
            for &(kw, label, tag) in BROWSER_MEETING_TITLE_KEYWORDS {
                if win.title_lower.contains(kw) {
                    return Some(MeetingEvent {
                        app_id: "browser-meeting",
                        app_name: label,
                        file_tag: tag,
                    });
                }
            }
        }
    }

    None
}

fn match_render_fallback_process(
    exe_lower: &str,
    pid: u32,
    windows: &[VisibleWindowInfo],
) -> Option<MeetingEvent> {
    for rule in DEDICATED_MEETING_RULES {
        if !rule.allow_render_window_fallback || !rule.exe_names.contains(&exe_lower) {
            continue;
        }
        // Teams / Zoom / Webex 存在音视频子进程与 UI 主窗口分属不同 PID 的多进程架构，按规则进程组匹配
        let has_meeting_window = windows.iter().any(|w| {
            let same_app = w.pid == pid
                || w.exe_lower
                    .as_deref()
                    .is_some_and(|e| rule.exe_names.contains(&e));
            same_app
                && rule
                    .meeting_window_keywords
                    .iter()
                    .any(|kw| w.title_lower.contains(kw))
        });
        if has_meeting_window {
            return Some(MeetingEvent {
                app_id: rule.app_id,
                app_name: rule.app_name,
                file_tag: rule.file_tag,
            });
        }
    }
    None
}

#[derive(Debug, Clone)]
enum AppTrackState {
    Pending { hits: u8 },
    Notified { last_seen: Instant },
}

/// 会议开始防抖与冷却跟踪器：
/// - 连续命中 `DEBOUNCE_CONSECUTIVE_HITS` 次才触发提醒；
/// - 同一会议期间只提醒一次；
/// - 会议音频会话消失持续 `RESET_GRACE_PERIOD` 后才允许下一次新会议再次提醒。
#[derive(Debug, Default)]
pub struct MeetingTracker {
    states: HashMap<&'static str, AppTrackState>,
}

impl MeetingTracker {
    pub fn clear(&mut self) {
        self.states.clear();
    }

    pub fn tick(&mut self, now: Instant, detected: &[MeetingEvent], suppressed: bool) -> Option<MeetingEvent> {
        let mut seen_ids: HashSet<&'static str> = HashSet::new();
        let mut to_notify: Option<MeetingEvent> = None;

        for event in detected {
            if !seen_ids.insert(event.app_id) {
                continue;
            }
            match self.states.get_mut(event.app_id) {
                Some(AppTrackState::Notified { last_seen }) => {
                    *last_seen = now;
                }
                Some(AppTrackState::Pending { hits }) => {
                    *hits = hits.saturating_add(1);
                    if *hits >= DEBOUNCE_CONSECUTIVE_HITS {
                        self.states
                            .insert(event.app_id, AppTrackState::Notified { last_seen: now });
                        if !suppressed && to_notify.is_none() {
                            to_notify = Some(event.clone());
                        }
                    }
                }
                None => {
                    self.states
                        .insert(event.app_id, AppTrackState::Pending { hits: 1 });
                }
            }
        }

        self.states.retain(|app_id, state| {
            if seen_ids.contains(app_id) {
                return true;
            }
            match state {
                AppTrackState::Pending { .. } => false,
                AppTrackState::Notified { last_seen } => {
                    now.saturating_duration_since(*last_seen) < RESET_GRACE_PERIOD
                }
            }
        });

        to_notify
    }
}

// ============================================================================
// Win32 / WASAPI 音频会话轮询实现
// ============================================================================

fn watcher_thread_main(
    stop_flag: Arc<AtomicBool>,
    enabled_flag: Arc<AtomicBool>,
    suppressed_flag: Arc<AtomicBool>,
    tx: Sender<MeetingEvent>,
) {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let com_ok = hr.is_ok();
    let self_pid = std::process::id();
    let mut tracker = MeetingTracker::default();

    while !stop_flag.load(Ordering::Relaxed) {
        if enabled_flag.load(Ordering::Relaxed) {
            let suppressed = suppressed_flag.load(Ordering::Relaxed);
            let detected = scan_active_meeting_apps(self_pid);
            if let Some(event) = tracker.tick(Instant::now(), &detected, suppressed) {
                if tx.send(event).is_err() {
                    break;
                }
            }
        } else {
            tracker.clear();
        }

        // 分段休眠 2 秒，确保关闭程序时 <= 200ms 快速退出线程
        for _ in 0..10 {
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(POLL_INTERVAL / 10);
        }
    }

    if com_ok {
        unsafe { CoUninitialize() };
    }
}

fn scan_active_meeting_apps(self_pid: u32) -> Vec<MeetingEvent> {
    let capture_pids = active_audio_session_pids(eCapture, self_pid);
    let mut results = Vec::new();
    let mut visible_windows_cache: Option<Vec<VisibleWindowInfo>> = None;

    for pid in capture_pids {
        let Some(exe) = process_exe_basename_lower(pid) else {
            continue;
        };
        if BROWSER_EXES.contains(&exe.as_str()) && visible_windows_cache.is_none() {
            visible_windows_cache = Some(enumerate_visible_windows());
        }
        let wins = visible_windows_cache.as_deref().unwrap_or(&[]);
        if let Some(ev) = match_capture_process(&exe, wins) {
            results.push(ev);
        }
    }

    // 若麦克风未激活（例如无麦或纯旁听），尝试专用会议客户端的播放流 + 会议窗口兜底
    if results.is_empty() {
        let render_pids = active_audio_session_pids(eRender, self_pid);
        for pid in render_pids {
            let Some(exe) = process_exe_basename_lower(pid) else {
                continue;
            };
            let is_fallback_candidate = DEDICATED_MEETING_RULES
                .iter()
                .any(|r| r.allow_render_window_fallback && r.exe_names.contains(&exe.as_str()));
            if !is_fallback_candidate {
                continue;
            }
            if visible_windows_cache.is_none() {
                visible_windows_cache = Some(enumerate_visible_windows());
            }
            let wins = visible_windows_cache.as_deref().unwrap_or(&[]);
            if let Some(ev) = match_render_fallback_process(&exe, pid, wins) {
                results.push(ev);
            }
        }
    }

    results
}

fn active_audio_session_pids(data_flow: EDataFlow, self_pid: u32) -> Vec<u32> {
    let mut pids = HashSet::new();
    unsafe {
        let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return Vec::new();
        };

        let Ok(collection) = enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let Ok(dev_count) = collection.GetCount() else {
            return Vec::new();
        };

        for dev_idx in 0..dev_count {
            let Ok(device) = collection.Item(dev_idx) else {
                continue;
            };
            let Ok(mgr): windows::core::Result<IAudioSessionManager2> =
                device.Activate(CLSCTX_ALL, None)
            else {
                continue;
            };
            let Ok(session_enum) = mgr.GetSessionEnumerator() else {
                continue;
            };
            let Ok(session_count) = session_enum.GetCount() else {
                continue;
            };
            for s_idx in 0..session_count {
                let Ok(ctrl) = session_enum.GetSession(s_idx) else {
                    continue;
                };
                if ctrl.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                if let Ok(pid) = ctrl2.GetProcessId()
                    && pid != 0
                    && pid != self_pid
                {
                    pids.insert(pid);
                }
            }
        }
    }
    pids.into_iter().collect()
}

fn process_exe_basename_lower(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
    }
}

fn enumerate_visible_windows() -> Vec<VisibleWindowInfo> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return BOOL(1);
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let read = GetWindowTextW(hwnd, &mut buf);
            if read <= 0 {
                return BOOL(1);
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&buf[..read as usize]).to_lowercase();
            let list = &mut *(lparam.0 as *mut Vec<(u32, String)>);
            list.push((pid, title));
            BOOL(1)
        }
    }

    let mut raw_list: Vec<(u32, String)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut raw_list as *mut _ as isize));
    }

    let mut exe_cache: HashMap<u32, Option<String>> = HashMap::new();
    raw_list
        .into_iter()
        .map(|(pid, title_lower)| {
            let exe_lower = exe_cache
                .entry(pid)
                .or_insert_with(|| process_exe_basename_lower(pid))
                .clone();
            VisibleWindowInfo {
                pid,
                exe_lower,
                title_lower,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_match_dedicated_and_browser_meetings() {
        assert_eq!(
            match_capture_process("wemeetapp.exe", &[]).map(|e| e.app_name),
            Some("腾讯会议")
        );
        assert_eq!(
            match_capture_process("ms-teams.exe", &[]).map(|e| e.app_name),
            Some("Microsoft Teams")
        );
        assert_eq!(
            match_capture_process("zoom.exe", &[]).map(|e| e.app_name),
            Some("Zoom")
        );
        assert_eq!(match_capture_process("notepad.exe", &[]), None);

        // 浏览器无会议标题时不误触发
        let normal_tab = vec![VisibleWindowInfo {
            pid: 100,
            exe_lower: Some("msedge.exe".into()),
            title_lower: "youtube - microsoft edge".into(),
        }];
        assert_eq!(match_capture_process("msedge.exe", &normal_tab), None);

        // 浏览器含 Google Meet 标题时正确识别（同浏览器进程）
        let meet_tab = vec![VisibleWindowInfo {
            pid: 100,
            exe_lower: Some("chrome.exe".into()),
            title_lower: "meet - abc-defg-hij - google chrome".into(),
        }];
        assert_eq!(
            match_capture_process("chrome.exe", &meet_tab).map(|e| e.app_name),
            Some("Google Meet")
        );

        // 非同浏览器/无关软件窗口含会议关键词时，Chrome 用麦不误触发
        let unrelated_win = vec![VisibleWindowInfo {
            pid: 200,
            exe_lower: Some("code.exe".into()),
            title_lower: "腾讯会议 纪要 - visual studio code".into(),
        }];
        assert_eq!(match_capture_process("chrome.exe", &unrelated_win), None);

        // 多进程会议客户端（如 Webex 音频子进程 webexmta.exe + UI 主进程 atmgr.exe）兜底正确命中
        let webex_windows = vec![VisibleWindowInfo {
            pid: 301,
            exe_lower: Some("atmgr.exe".into()),
            title_lower: "cisco webex meeting".into(),
        }];
        assert_eq!(
            match_render_fallback_process("webexmta.exe", 999, &webex_windows).map(|e| e.app_name),
            Some("Cisco Webex")
        );
    }

    #[test]
    fn test_meeting_tracker_debounce_cooldown_and_reset() {
        let mut tracker = MeetingTracker::default();
        let t0 = Instant::now();
        let zoom = vec![MeetingEvent {
            app_id: "zoom",
            app_name: "Zoom",
            file_tag: "Zoom",
        }];

        // 第 1 次命中仅防抖不触发
        assert_eq!(tracker.tick(t0, &zoom, false), None);
        // 连续第 2 次命中触发提醒
        assert_eq!(
            tracker.tick(t0 + Duration::from_secs(2), &zoom, false),
            Some(zoom[0].clone())
        );
        // 同场会议持续期间不重复触发
        assert_eq!(tracker.tick(t0 + Duration::from_secs(4), &zoom, false), None);
        // 短暂中断 8 秒（< 15s 宽限）恢复后仍不重复触发
        assert_eq!(tracker.tick(t0 + Duration::from_secs(12), &[], false), None);
        assert_eq!(tracker.tick(t0 + Duration::from_secs(14), &zoom, false), None);

        // 会议结束超过 15 秒后重置，新会议可再次触发
        assert_eq!(tracker.tick(t0 + Duration::from_secs(35), &[], false), None);
        assert_eq!(tracker.tick(t0 + Duration::from_secs(37), &zoom, false), None);
        assert_eq!(
            tracker.tick(t0 + Duration::from_secs(39), &zoom, false),
            Some(zoom[0].clone())
        );
    }

    #[test]
    fn test_meeting_tracker_suppression_does_not_popup() {
        let mut tracker = MeetingTracker::default();
        let t0 = Instant::now();
        let teams = vec![MeetingEvent {
            app_id: "teams",
            app_name: "Microsoft Teams",
            file_tag: "Teams",
        }];
        assert_eq!(tracker.tick(t0, &teams, true), None);
        assert_eq!(tracker.tick(t0 + Duration::from_secs(2), &teams, true), None);
        // 同一场会议即使取消抑制也不再补弹
        assert_eq!(tracker.tick(t0 + Duration::from_secs(4), &teams, false), None);
    }
}
