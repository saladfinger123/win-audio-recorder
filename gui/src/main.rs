#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod meeting;
mod platform;
mod reminder;
mod state;
mod tray;
mod ui;

use anyhow::{Context as _, Result, anyhow};
use audio::{ActiveRecording, OutputFormat, RecordingConfig};
use gpui::{
    App, AppContext as _, Bounds, Entity, QuitMode, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, WindowVisibility, point, px, size,
};
use gpui_platform::application;
use meeting::{MeetingEvent, MeetingWatcherHandle};
use platform::{
    acquire_single_instance_or_wake, attach_parent_console_if_needed, format_hms, format_size,
};
use reminder::{REMINDER_HEIGHT, REMINDER_SCREEN_MARGIN, REMINDER_WIDTH, ReminderCardView};
use state::RecorderStore;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tray::{TrayCommand, TrayHandle};
use ui::{
    DEFAULT_WINDOW_WIDTH, EmbeddedAssets, INITIAL_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT,
    MIN_WINDOW_WIDTH, RecorderView,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct CliArgs {
    version: bool,
    duration: Option<f64>,
    output: Option<PathBuf>,
    format: OutputFormat,
    no_mic: bool,
    minimized: bool,
    test_reminder: bool,
}

fn parse_cli_args() -> Result<CliArgs> {
    let mut parsed = CliArgs {
        version: false,
        duration: None,
        output: None,
        format: OutputFormat::Mp3,
        no_mic: false,
        minimized: false,
        test_reminder: false,
    };
    let mut format_explicit = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => parsed.version = true,
            "--no-mic" => parsed.no_mic = true,
            "--minimized" => parsed.minimized = true,
            "--test-reminder" => parsed.test_reminder = true,
            "--duration" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow!("--duration 需要一个秒数参数"))?;
                let secs: f64 = val
                    .parse()
                    .with_context(|| format!("无效的 --duration 数值：{val}"))?;
                if !secs.is_finite() || secs <= 0.0 {
                    return Err(anyhow!("--duration 必须大于 0"));
                }
                parsed.duration = Some(secs);
            }
            "--output" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow!("--output 需要一个文件路径参数"))?;
                parsed.output = Some(PathBuf::from(val));
            }
            "--format" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow!("--format 需要 mp3 或 wav"))?;
                parsed.format = match val.to_ascii_lowercase().as_str() {
                    "mp3" => OutputFormat::Mp3,
                    "wav" => OutputFormat::Wav,
                    _ => return Err(anyhow!("不支持的格式：{val}（仅支持 mp3 或 wav）")),
                };
                format_explicit = true;
            }
            other => return Err(anyhow!("未知参数：{other}")),
        }
    }

    if let Some(ext) = parsed
        .output
        .as_ref()
        .and_then(|p| p.extension())
        .and_then(|s| s.to_str())
    {
        let inferred = match ext.to_ascii_lowercase().as_str() {
            "wav" => Some(OutputFormat::Wav),
            "mp3" => Some(OutputFormat::Mp3),
            _ => None,
        };
        if let Some(ext_fmt) = inferred {
            if !format_explicit {
                parsed.format = ext_fmt;
            } else if parsed.format != ext_fmt {
                return Err(anyhow!(
                    "--format {} 与 --output 扩展名 .{} 不一致",
                    parsed.format.ext(),
                    ext_fmt.ext()
                ));
            }
        }
    }

    Ok(parsed)
}

fn run_headless_duration(cli: CliArgs) -> Result<()> {
    let secs = cli.duration.expect("duration checked");
    let config = RecordingConfig {
        output_device_id: None,
        input_device_id: None,
        include_mic: !cli.no_mic,
        format: cli.format,
        output_override: cli.output,
    };
    let recording = ActiveRecording::start(config)?;
    std::thread::sleep(Duration::from_secs_f64(secs));
    let res = recording.stop()?;
    for w in &res.warnings {
        println!("[提示] {w}");
    }
    println!("已保存：{}", res.path.display());
    println!(
        "时长：{}（{:.2} 秒） | 大小：{}",
        format_hms(res.duration_secs),
        res.duration_secs,
        format_size(res.file_size_bytes)
    );
    Ok(())
}

#[derive(Default)]
struct WindowCoordinator {
    main_window: Option<WindowHandle<RecorderView>>,
    opening_main: bool,
    reminder_window: Option<WindowHandle<ReminderCardView>>,
    opening_reminder: bool,
    has_tray: bool,
}

fn open_or_focus_main_window(
    store: &Entity<RecorderStore>,
    coord: &Rc<RefCell<WindowCoordinator>>,
    cx: &mut App,
) {
    // 立即释放 RefCell 借用，避免后续 update / 清理过期句柄时触发 BorrowMutError panic
    let existing = coord.borrow().main_window;
    if let Some(existing) = existing {
        let alive = existing
            .update(cx, |view, window, cx| {
                window.activate_window();
                view.focus_handle.focus(window, cx);
            })
            .is_ok();
        if alive {
            cx.activate(true);
            return;
        }
        coord.borrow_mut().main_window = None;
    }

    {
        let mut c = coord.borrow_mut();
        if c.opening_main {
            return;
        }
        c.opening_main = true;
    }

    let bounds = Bounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH), px(INITIAL_WINDOW_HEIGHT)),
        cx,
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
        titlebar: Some(TitlebarOptions {
            title: Some(format!("录制电脑音频 — Win Audio Recorder v{VERSION}").into()),
            ..Default::default()
        }),
        is_resizable: true,
        is_minimizable: true,
        ..Default::default()
    };

    let store_clone = store.clone();
    let coord_for_build = Rc::clone(coord);
    let coord_for_done = Rc::clone(coord);
    let open_task = cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| RecorderView::new(store_clone.clone(), cx));
        let focus_handle = view.read(cx).focus_handle.clone();
        focus_handle.focus(window, cx);

        // 最小化按钮（_）：托盘可用时收起到系统托盘，托盘不可用时保留正常最小化
        let was_visible = Rc::new(Cell::new(window.visibility().is_visible()));
        let was_visible_for_obs = Rc::clone(&was_visible);
        let coord_for_min = Rc::clone(&coord_for_build);
        window
            .observe_window_visibility(move |visibility, window, _cx| {
                if visibility.is_visible() {
                    was_visible_for_obs.set(true);
                } else if was_visible_for_obs.get()
                    && visibility == WindowVisibility::Hidden
                    && coord_for_min.borrow().has_tray
                {
                    coord_for_min.borrow_mut().main_window = None;
                    window.remove_window();
                }
            })
            .detach();

        // 关闭按钮（X）：托盘可用且开启 close_to_tray（或录音中）时收起到托盘，否则正常退出
        let coord_for_close = Rc::clone(&coord_for_build);
        let store_for_close = store_clone.clone();
        window.on_window_should_close(cx, move |_, cx| {
            let has_tray = {
                let mut c = coord_for_close.borrow_mut();
                c.main_window = None;
                c.has_tray
            };
            let should_quit = {
                let s = store_for_close.read(cx);
                !has_tray || (!s.close_to_tray && !s.is_recording())
            };
            if should_quit {
                cx.quit();
            }
            true
        });

        view
    });

    cx.spawn(async move |cx| {
        let res = open_task.await;
        let opened = {
            let mut c = coord_for_done.borrow_mut();
            c.opening_main = false;
            if let Ok(handle) = res {
                c.main_window = Some(handle);
                true
            } else {
                false
            }
        };
        if opened {
            let _ = cx.update(|cx| cx.activate(true));
        }
    })
    .detach();
}

fn show_meeting_reminder_card(
    store: &Entity<RecorderStore>,
    coord: &Rc<RefCell<WindowCoordinator>>,
    meeting: MeetingEvent,
    cx: &mut App,
) {
    // 防止连续事件在 open_task.await 完成前并发叠出多张卡片
    {
        let mut c = coord.borrow_mut();
        if c.opening_reminder {
            return;
        }
        c.opening_reminder = true;
    }

    // 若已有旧提醒卡片，先取出并释放借用后再关闭
    let old = coord.borrow_mut().reminder_window.take();
    if let Some(old) = old {
        let _ = old.update(cx, |_, window, _| {
            window.remove_window();
        });
    }

    let primary_visible = cx
        .primary_display()
        .map(|d| d.visible_bounds())
        .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(720.0))));

    let card_size = size(px(REMINDER_WIDTH), px(REMINDER_HEIGHT));
    let margin = px(REMINDER_SCREEN_MARGIN);
    let origin = point(
        primary_visible.origin.x + primary_visible.size.width - card_size.width - margin,
        primary_visible.origin.y + primary_visible.size.height - card_size.height - margin,
    );

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, card_size))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };

    let store_clone = store.clone();
    let store_for_done = store.clone();
    let coord_for_build = Rc::clone(coord);
    let coord_for_done = Rc::clone(coord);
    let open_task = cx.open_window(options, move |window, cx| {
        let coord_for_close = Rc::clone(&coord_for_build);
        window.on_window_should_close(cx, move |_, _| {
            coord_for_close.borrow_mut().reminder_window = None;
            true
        });
        cx.new(|cx| ReminderCardView::new(store_clone, meeting, window, cx))
    });

    cx.spawn(async move |cx| {
        let res = open_task.await;
        if let Ok(handle) = res {
            let suppressed =
                cx.update(|cx| store_for_done.read(cx).should_suppress_meeting_reminder());
            if suppressed {
                coord_for_done.borrow_mut().opening_reminder = false;
                let _ = cx.update(|cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
                return;
            }
            let mut c = coord_for_done.borrow_mut();
            c.opening_reminder = false;
            c.reminder_window = Some(handle);
        } else {
            coord_for_done.borrow_mut().opening_reminder = false;
        }
    })
    .detach();
}

fn main() -> Result<()> {
    let cli = match parse_cli_args() {
        Ok(c) => c,
        Err(err) => {
            attach_parent_console_if_needed();
            return Err(err);
        }
    };
    if cli.version {
        attach_parent_console_if_needed();
        println!("win-audio-recorder-gui {VERSION}");
        return Ok(());
    }
    if cli.duration.is_some() {
        attach_parent_console_if_needed();
        return run_headless_duration(cli);
    }

    // 单实例保护：若后台托盘已有实例，非 --minimized 启动时唤醒其主窗口并退出
    let _single_instance = match acquire_single_instance_or_wake(!cli.minimized)? {
        Some(guard) => guard,
        None => return Ok(()),
    };

    let start_minimized = cli.minimized;
    let test_reminder = cli.test_reminder;

    // 捕获未预期 panic 写入临时日志，便于 GUI 无控制台模式下排障
    std::panic::set_hook(Box::new(|info| {
        let dir = std::env::temp_dir().join("win-audio-recorder");
        let _ = std::fs::create_dir_all(&dir);
        let log_path = dir.join("last-crash.log");
        let _ = std::fs::write(&log_path, format!("{info}\n"));
    }));

    application()
        .with_assets(EmbeddedAssets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            let store = cx.new(RecorderStore::new);
            let coord = Rc::new(RefCell::new(WindowCoordinator::default()));

            // 统一监听所有窗口关闭事件（含 X、最小化、顶栏「托盘」按钮 remove_window 与提醒卡片自动收起）
            let coord_for_closed = Rc::clone(&coord);
            cx.on_window_closed(move |_cx, closed_id| {
                let mut c = coord_for_closed.borrow_mut();
                if c.main_window
                    .is_some_and(|h| h.window_id() == closed_id)
                {
                    c.main_window = None;
                }
                if c.reminder_window
                    .is_some_and(|h| h.window_id() == closed_id)
                {
                    c.reminder_window = None;
                }
            })
            .detach();

            let (tray_tx, tray_rx) = std::sync::mpsc::channel::<TrayCommand>();
            let (meeting_tx, meeting_rx) = std::sync::mpsc::channel::<MeetingEvent>();
            let shutdown_done = Arc::new((Mutex::new(false), Condvar::new()));

            // 后台录制中途异常中断时自动拉起主窗口，避免静默进入 pending_save 后被误删
            let wake_tx = tray_tx.clone();
            store.update(cx, |s, _| {
                s.set_unexpected_stop_callback(Arc::new(move || {
                    let _ = wake_tx.send(TrayCommand::ShowMainWindow);
                }));
            });

            let initial_tray_state = store.read(cx).tray_visual_state();
            let tray_handle = match TrayHandle::spawn(
                initial_tray_state,
                tray_tx,
                Some(Arc::clone(&shutdown_done)),
            ) {
                Ok(h) => {
                    coord.borrow_mut().has_tray = true;
                    Some(Arc::new(Mutex::new(h)))
                }
                Err(err) => {
                    eprintln!("[warn] 初始化系统托盘失败：{err}");
                    None
                }
            };

            if let Some(tray_arc) = tray_handle.clone() {
                store.update(cx, |s, _| {
                    s.set_tray_sync(Arc::new(move |visual| {
                        if let Ok(guard) = tray_arc.lock() {
                            guard.update_state(visual);
                        }
                    }));
                });
            }

            let (initial_enabled, initial_suppressed) = {
                let s = store.read(cx);
                (s.meeting_reminder_enabled, s.should_suppress_meeting_reminder())
            };
            let meeting_watcher =
                MeetingWatcherHandle::spawn(initial_enabled, initial_suppressed, meeting_tx)
                    .ok()
                    .map(|h| Arc::new(Mutex::new(h)));

            // 监听 store 变更，实时同步会议检测总开关与抑制状态（关闭时真正暂停轮询）
            if let Some(watcher_arc) = meeting_watcher.clone() {
                cx.observe(&store, move |store, cx| {
                    let (enabled, suppressed) = {
                        let s = store.read(cx);
                        (s.meeting_reminder_enabled, s.should_suppress_meeting_reminder())
                    };
                    if let Ok(guard) = watcher_arc.lock() {
                        guard.set_enabled(enabled);
                        guard.set_suppressed(suppressed);
                    }
                })
                .detach();
            }

            // 真正退出进程时安全落盘保存进行中的录音、清理暂存并注销托盘图标
            let store_for_quit = store.clone();
            let tray_for_quit = tray_handle.clone();
            let watcher_for_quit = meeting_watcher.clone();
            cx.on_app_quit(move |cx| {
                store_for_quit.update(cx, |s, cx| s.finalize_for_app_quit(cx));
                if let Some(w) = watcher_for_quit.as_ref()
                    && let Ok(mut guard) = w.lock()
                {
                    guard.shutdown();
                }
                if let Some(t) = tray_for_quit.as_ref()
                    && let Ok(mut guard) = t.lock()
                {
                    guard.shutdown();
                }
                async {}
            })
            .detach();

            // 主窗口启动（--minimized 且托盘成功初始化时静默驻留托盘；托盘不可用时强制打开主窗口防僵尸进程）
            if !start_minimized || tray_handle.is_none() {
                open_or_focus_main_window(&store, &coord, cx);
            }

            // 开发/自检辅助：--test-reminder 延迟弹出测试会议提醒卡片
            if test_reminder {
                let store_for_test = store.clone();
                let coord_for_test = Rc::clone(&coord);
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(450))
                        .await;
                    let _ = cx.update(|cx| {
                        show_meeting_reminder_card(
                            &store_for_test,
                            &coord_for_test,
                            MeetingEvent {
                                app_id: "wemeet",
                                app_name: "腾讯会议",
                                file_tag: "腾讯会议",
                            },
                            cx,
                        );
                    });
                })
                .detach();
            }

            // 轻量前台事件桥接：消费托盘命令与会议开始事件
            let store_for_loop = store.clone();
            let coord_for_loop = Rc::clone(&coord);
            let shutdown_done_for_loop = Arc::clone(&shutdown_done);
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;

                    let mut tray_cmds = Vec::new();
                    while let Ok(cmd) = tray_rx.try_recv() {
                        tray_cmds.push(cmd);
                    }
                    let mut meeting_events = Vec::new();
                    while let Ok(ev) = meeting_rx.try_recv() {
                        meeting_events.push(ev);
                    }

                    if tray_cmds.is_empty() && meeting_events.is_empty() {
                        continue;
                    }

                    let keep_running = cx
                        .update(|cx| {
                            for cmd in tray_cmds {
                                match cmd {
                                    TrayCommand::ShowMainWindow => {
                                        open_or_focus_main_window(
                                            &store_for_loop,
                                            &coord_for_loop,
                                            cx,
                                        );
                                    }
                                    TrayCommand::ToggleRecording => {
                                        let was_recording = store_for_loop.read(cx).is_recording();
                                        let has_pending = store_for_loop.read(cx).has_pending();
                                        if was_recording {
                                            store_for_loop
                                                .update(cx, |s, cx| s.stop_recording(cx));
                                            // 停录后自动拉起主窗口，便于用户选择保存或不保存
                                            open_or_focus_main_window(
                                                &store_for_loop,
                                                &coord_for_loop,
                                                cx,
                                            );
                                        } else if has_pending {
                                            open_or_focus_main_window(
                                                &store_for_loop,
                                                &coord_for_loop,
                                                cx,
                                            );
                                        } else {
                                            let started = store_for_loop
                                                .update(cx, |s, cx| s.start_recording(cx));
                                            if !started {
                                                // 启动失败时拉起主窗口展示错误提示，避免托盘点击无反馈
                                                open_or_focus_main_window(
                                                    &store_for_loop,
                                                    &coord_for_loop,
                                                    cx,
                                                );
                                            }
                                        }
                                    }
                                    TrayCommand::ToggleMeetingReminder => {
                                        store_for_loop
                                            .update(cx, |s, cx| s.toggle_meeting_reminder(cx));
                                    }
                                    TrayCommand::ToggleStartup => {
                                        store_for_loop.update(cx, |s, cx| s.toggle_startup(cx));
                                    }
                                    TrayCommand::QuitApp => {
                                        let (rem, main) = {
                                            let mut c = coord_for_loop.borrow_mut();
                                            (c.reminder_window.take(), c.main_window.take())
                                        };
                                        if let Some(rem) = rem {
                                            let _ = rem.update(cx, |_, window, _| {
                                                window.remove_window();
                                            });
                                        }
                                        if let Some(main) = main {
                                            let _ = main.update(cx, |_, window, _| {
                                                window.remove_window();
                                            });
                                        }
                                        cx.quit();
                                        return false;
                                    }
                                    TrayCommand::SystemShutdown => {
                                        store_for_loop
                                            .update(cx, |s, cx| s.finalize_for_app_quit(cx));
                                        let (lock, cv) = &*shutdown_done_for_loop;
                                        if let Ok(mut finished) = lock.lock() {
                                            *finished = true;
                                            cv.notify_all();
                                        }
                                        cx.quit();
                                        return false;
                                    }
                                }
                            }

                            if let Some(ev) = meeting_events.into_iter().last()
                                && !store_for_loop
                                    .read(cx)
                                    .should_suppress_meeting_reminder()
                            {
                                show_meeting_reminder_card(
                                    &store_for_loop,
                                    &coord_for_loop,
                                    ev,
                                    cx,
                                );
                            }

                            true
                        });

                    if !keep_running {
                        break;
                    }
                }
            })
            .detach();
        });

    Ok(())
}
