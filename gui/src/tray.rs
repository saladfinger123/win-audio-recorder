use crate::platform::{TRAY_WINDOW_CLASS_NAME, WM_APP_SHOW_MAIN, format_hms};
use crate::state::{TrayRecordingPhase, TrayVisualState};
use anyhow::{Result, anyhow};
use std::cell::Cell;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, HICON, IMAGE_ICON, LR_SHARED, LoadImageW, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, SetMenuDefaultItem,
    SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_DESTROY, WM_ENDSESSION,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

const TRAY_ICON_ID: u32 = 1;
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_APP_SYNC_TRAY: u32 = WM_APP + 3;
const WM_APP_SHUTDOWN: u32 = WM_APP + 4;

const CMD_OPEN_MAIN: usize = 1001;
const CMD_TOGGLE_RECORD: usize = 1002;
const CMD_TOGGLE_MEETING_REMINDER: usize = 1003;
const CMD_TOGGLE_STARTUP: usize = 1004;
const CMD_QUIT: usize = 1005;
const CMD_UPDATE: usize = 1006;
const SHOW_DEBOUNCE: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowMainWindow,
    ToggleRecording,
    ToggleMeetingReminder,
    ToggleStartup,
    CheckForUpdates,
    StartUpdateFromTray,
    QuitApp,
    SystemShutdown,
}

pub type ShutdownSignal = Arc<(Mutex<bool>, Condvar)>;

/// 跨线程句柄：用于更新托盘状态（图标/悬停提示）以及在退出时清理托盘图标。
pub struct TrayHandle {
    hwnd_raw: isize,
    shared_state: Arc<Mutex<TrayVisualState>>,
    thread: Option<JoinHandle<()>>,
}

impl TrayHandle {
    pub fn spawn(
        initial: TrayVisualState,
        tx: Sender<TrayCommand>,
        shutdown_done: Option<ShutdownSignal>,
    ) -> Result<Self> {
        let shared_state = Arc::new(Mutex::new(initial));
        let thread_state = Arc::clone(&shared_state);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<isize>>();

        let thread = thread::Builder::new()
            .name("war-tray".into())
            .spawn(move || tray_thread_main(thread_state, tx, shutdown_done, ready_tx))?;

        let hwnd_raw = ready_rx
            .recv()
            .map_err(|_| anyhow!("托盘线程初始化意外退出"))??;

        Ok(Self {
            hwnd_raw,
            shared_state,
            thread: Some(thread),
        })
    }

    pub fn update_state(&self, state: TrayVisualState) {
        if let Ok(mut guard) = self.shared_state.lock() {
            *guard = state;
        }
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_SYNC_TRAY, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn shutdown(&mut self) {
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_SHUTDOWN, WPARAM(0), LPARAM(0));
            }
            self.hwnd_raw = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct TrayWindowCtx {
    tx: Sender<TrayCommand>,
    shared_state: Arc<Mutex<TrayVisualState>>,
    shutdown_done: Option<ShutdownSignal>,
    icon_idle: HICON,
    icon_recording: HICON,
    taskbar_created_msg: u32,
    last_show_at: Cell<Option<Instant>>,
}

impl TrayWindowCtx {
    fn emit_show_debounced(&self, now: Instant) {
        if let Some(prev) = self.last_show_at.get()
            && now.saturating_duration_since(prev) < SHOW_DEBOUNCE
        {
            return;
        }
        self.last_show_at.set(Some(now));
        let _ = self.tx.send(TrayCommand::ShowMainWindow);
    }
}

fn tray_thread_main(
    shared_state: Arc<Mutex<TrayVisualState>>,
    tx: Sender<TrayCommand>,
    shutdown_done: Option<ShutdownSignal>,
    ready_tx: std::sync::mpsc::Sender<Result<isize>>,
) {
    unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            let _ = ready_tx.send(Err(anyhow!("无法获取模块句柄")));
            return;
        };

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: TRAY_WINDOW_CLASS_NAME,
            ..Default::default()
        };
        let atom = RegisterClassW(&wc);
        let hwnd_res = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0),
            TRAY_WINDOW_CLASS_NAME,
            w!("WinAudioRecorderTray"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        );
        let hwnd = match hwnd_res {
            Ok(h) => h,
            Err(err) => {
                let _ = ready_tx.send(Err(anyhow!(
                    "创建托盘消息窗口失败（atom={atom}, err={err}）"
                )));
                return;
            }
        };

        let cx_sm = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy_sm = GetSystemMetrics(SM_CYSMICON).max(16);
        let icon_idle = load_embedded_icon(hinstance.into(), 1, cx_sm, cy_sm);
        let icon_recording = load_embedded_icon(hinstance.into(), 2, cx_sm, cy_sm);
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        let ctx = Box::new(TrayWindowCtx {
            tx,
            shared_state,
            shutdown_done,
            icon_idle,
            icon_recording: if icon_recording.is_invalid() {
                icon_idle
            } else {
                icon_recording
            },
            taskbar_created_msg,
            last_show_at: Cell::new(None),
        });
        let ctx_ptr = Box::into_raw(ctx);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);

        add_or_update_tray_icon(hwnd, &*ctx_ptr, true);
        let _ = ready_tx.send(Ok(hwnd.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // 清理托盘图标与堆上下文
        remove_tray_icon(hwnd);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(ctx_ptr));
    }
}

unsafe fn load_embedded_icon(
    hinstance: windows::Win32::Foundation::HINSTANCE,
    res_id: usize,
    cx: i32,
    cy: i32,
) -> HICON {
    unsafe {
        LoadImageW(
            Some(hinstance),
            PCWSTR(res_id as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

unsafe fn add_or_update_tray_icon(hwnd: HWND, ctx: &TrayWindowCtx, is_add: bool) {
    let state = ctx
        .shared_state
        .lock()
        .map(|g| g.clone())
        .unwrap_or(TrayVisualState {
            phase: TrayRecordingPhase::Idle,
            meeting_reminder_enabled: true,
            startup_enabled: false,
            available_update_version: None,
            orphan_count: 0,
        });

    let icon = match state.phase {
        TrayRecordingPhase::Recording { .. } => ctx.icon_recording,
        TrayRecordingPhase::Idle | TrayRecordingPhase::PendingSave => ctx.icon_idle,
    };

    let tip = format_tray_tooltip(&state);
    let mut sz_tip = [0u16; 128];
    for (dst, src) in sz_tip.iter_mut().take(127).zip(tip.encode_utf16()) {
        *dst = src;
    }

    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: icon,
        szTip: sz_tip,
        ..Default::default()
    };

    unsafe {
        if is_add {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        } else if !Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
            // Explorer 尚未就绪导致首次 NIM_ADD 失败时，自动回退重建托盘图标
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

fn format_tray_tooltip(state: &TrayVisualState) -> String {
    match state.phase {
        TrayRecordingPhase::Recording { elapsed_secs } => {
            format!(
                "Win Audio Recorder v{APP_VERSION} — 录音中 {}",
                format_hms(elapsed_secs as f64)
            )
        }
        TrayRecordingPhase::PendingSave => {
            format!("Win Audio Recorder v{APP_VERSION} — 待确认保存录音")
        }
        TrayRecordingPhase::Idle => {
            if state.orphan_count > 0 {
                format!(
                    "Win Audio Recorder v{APP_VERSION} — 有 {} 条未保存录音待恢复",
                    state.orphan_count
                )
            } else if let Some(ver) = state.available_update_version.as_deref() {
                format!("Win Audio Recorder v{APP_VERSION} — 有新版本 v{ver}")
            } else if state.meeting_reminder_enabled {
                format!("Win Audio Recorder v{APP_VERSION} — 待机（会议提醒已开启）")
            } else {
                format!("Win Audio Recorder v{APP_VERSION} — 待机")
            }
        }
    }
}

unsafe fn show_context_menu(hwnd: HWND, ctx: &TrayWindowCtx) {
    let state = ctx
        .shared_state
        .lock()
        .map(|g| g.clone())
        .unwrap_or(TrayVisualState {
            phase: TrayRecordingPhase::Idle,
            meeting_reminder_enabled: true,
            startup_enabled: false,
            available_update_version: None,
            orphan_count: 0,
        });

    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };

        let _ = AppendMenuW(hmenu, MF_STRING, CMD_OPEN_MAIN, w!("打开主界面"));
        let _ = SetMenuDefaultItem(hmenu, CMD_OPEN_MAIN as u32, 0);

        match state.phase {
            TrayRecordingPhase::Recording { .. } => {
                let _ = AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_RECORD, w!("停止录音"));
            }
            TrayRecordingPhase::PendingSave => {
                let _ = AppendMenuW(
                    hmenu,
                    MF_STRING,
                    CMD_TOGGLE_RECORD,
                    w!("待确认保存（打开主界面）"),
                );
            }
            TrayRecordingPhase::Idle => {
                let _ = AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_RECORD, w!("开始录音"));
            }
        }

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let reminder_flags = MF_STRING
            | if state.meeting_reminder_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            hmenu,
            reminder_flags,
            CMD_TOGGLE_MEETING_REMINDER,
            w!("会议开始自动提醒"),
        );

        let startup_flags = MF_STRING
            | if state.startup_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            hmenu,
            startup_flags,
            CMD_TOGGLE_STARTUP,
            w!("开机自启动（最小化到托盘）"),
        );

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        if let Some(ver) = state.available_update_version.as_deref() {
            let label_wide: Vec<u16> = format!("发现新版本 v{ver}（一键更新）")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let _ = AppendMenuW(hmenu, MF_STRING, CMD_UPDATE, PCWSTR(label_wide.as_ptr()));
        } else {
            let _ = AppendMenuW(hmenu, MF_STRING, CMD_UPDATE, w!("检查更新"));
        }

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_QUIT, w!("退出程序"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let selected = TrackPopupMenuEx(
            hmenu,
            (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_LEFTALIGN).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        let cmd = match selected.0 as usize {
            CMD_OPEN_MAIN => Some(TrayCommand::ShowMainWindow),
            CMD_TOGGLE_RECORD => Some(TrayCommand::ToggleRecording),
            CMD_TOGGLE_MEETING_REMINDER => Some(TrayCommand::ToggleMeetingReminder),
            CMD_TOGGLE_STARTUP => Some(TrayCommand::ToggleStartup),
            CMD_UPDATE => Some(if state.available_update_version.is_some() {
                TrayCommand::StartUpdateFromTray
            } else {
                TrayCommand::CheckForUpdates
            }),
            CMD_QUIT => Some(TrayCommand::QuitApp),
            _ => None,
        };
        if let Some(cmd) = cmd {
            let _ = ctx.tx.send(cmd);
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWindowCtx;
        if !ptr.is_null() {
            let ctx = &*ptr;
            if msg == ctx.taskbar_created_msg && ctx.taskbar_created_msg != 0 {
                add_or_update_tray_icon(hwnd, ctx, true);
                return LRESULT(0);
            }
            match msg {
                WM_TRAY_CALLBACK => {
                    let event = (lparam.0 & 0xFFFF) as u32;
                    match event {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            ctx.emit_show_debounced(Instant::now());
                        }
                        WM_RBUTTONUP => {
                            show_context_menu(hwnd, ctx);
                        }
                        _ => {}
                    }
                    return LRESULT(0);
                }
                WM_APP_SHOW_MAIN => {
                    ctx.emit_show_debounced(Instant::now());
                    return LRESULT(0);
                }
                WM_APP_SYNC_TRAY => {
                    add_or_update_tray_icon(hwnd, ctx, false);
                    return LRESULT(0);
                }
                WM_APP_SHUTDOWN => {
                    remove_tray_icon(hwnd);
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                WM_QUERYENDSESSION => {
                    return LRESULT(1);
                }
                WM_ENDSESSION => {
                    if wparam.0 != 0 {
                        let _ = ctx.tx.send(TrayCommand::SystemShutdown);
                        if let Some(done) = ctx.shutdown_done.as_ref() {
                            let (lock, cv) = &**done;
                            if let Ok(guard) = lock.lock() {
                                let _ = cv.wait_timeout_while(
                                    guard,
                                    Duration::from_secs(4),
                                    |finished| !*finished,
                                );
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tray_tooltip_formatting() {
        let idle = TrayVisualState {
            phase: TrayRecordingPhase::Idle,
            meeting_reminder_enabled: true,
            startup_enabled: false,
            available_update_version: None,
            orphan_count: 0,
        };
        let idle_tip = format_tray_tooltip(&idle);
        assert!(idle_tip.contains("会议提醒已开启"));
        assert!(idle_tip.contains(&format!("v{APP_VERSION}")));

        let with_orphans = TrayVisualState {
            phase: TrayRecordingPhase::Idle,
            meeting_reminder_enabled: true,
            startup_enabled: false,
            available_update_version: Some("1.4.0".to_string()),
            orphan_count: 2,
        };
        let orphan_tip = format_tray_tooltip(&with_orphans);
        assert!(orphan_tip.contains("有 2 条未保存录音待恢复"));

        let with_update = TrayVisualState {
            phase: TrayRecordingPhase::Idle,
            meeting_reminder_enabled: true,
            startup_enabled: false,
            available_update_version: Some("1.3.0".to_string()),
            orphan_count: 0,
        };
        let update_tip = format_tray_tooltip(&with_update);
        assert!(update_tip.contains("有新版本 v1.3.0"));

        let rec = TrayVisualState {
            phase: TrayRecordingPhase::Recording { elapsed_secs: 125 },
            meeting_reminder_enabled: true,
            startup_enabled: false,
            available_update_version: Some("1.3.0".to_string()),
            orphan_count: 0,
        };
        let rec_tip = format_tray_tooltip(&rec);
        assert!(rec_tip.contains("00:02:05"));
        assert!(rec_tip.contains(&format!("v{APP_VERSION}")));
    }

    #[test]
    fn test_tray_spawn_find_and_shutdown() {
        use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut handle = TrayHandle::spawn(
            TrayVisualState {
                phase: TrayRecordingPhase::Idle,
                meeting_reminder_enabled: true,
                startup_enabled: false,
                available_update_version: None,
                orphan_count: 0,
            },
            tx,
            None,
        )
        .expect("TrayHandle::spawn failed");
        let found = unsafe { FindWindowW(TRAY_WINDOW_CLASS_NAME, PCWSTR::null()) };
        assert!(
            found.as_ref().is_ok_and(|h| !h.is_invalid()),
            "FindWindowW did not locate tray message window: {found:?}"
        );
        handle.shutdown();
    }
}
