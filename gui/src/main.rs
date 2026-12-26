#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod meeting;
mod platform;
mod reminder;
mod state;
mod tray;
mod ui;
mod updater;

use anyhow::{Context as _, Result, anyhow};
use audio::{ActiveRecording, DeviceSelection, OutputFormat, RecordingConfig};
use gpui::{
    App, AppContext as _, Bounds, Entity, QuitMode, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, WindowVisibility, point, px, size,
};
use gpui_platform::application;
use meeting::{MeetingEvent, MeetingWatcherHandle};
use platform::{
    RectF, SingleInstanceGuard, acquire_single_instance_with_retry, attach_parent_console_if_needed,
    format_hms, format_size, is_system_reduce_motion_enabled, resolve_compact_origin,
};
use reminder::{
    REMINDER_HEIGHT, REMINDER_SCREEN_MARGIN, REMINDER_WIDTH, ReminderCardView, UpdateCardView,
};
use state::{RecorderStore, WindowCloseDecision, decide_main_window_close};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tray::{TrayCommand, TrayHandle};
use ui::{
    COMPACT_SCREEN_MARGIN, COMPACT_WINDOW_HEIGHT, COMPACT_WINDOW_WIDTH, DEFAULT_WINDOW_WIDTH,
    EmbeddedAssets, INITIAL_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH, RecorderView,
    compact::CompactRecorderView, new_compact_view,
};
use updater::{
    ReleaseInfo, rollback_executable_swap, spawn_cleanup_old_thread, swap_executable_in_place,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const AUTO_UPDATE_INITIAL_DELAY: Duration = Duration::from_secs(4);
const AUTO_UPDATE_INTERVAL: Duration = Duration::from_secs(24 * 3600);

struct CliArgs {
    version: bool,
    duration: Option<f64>,
    output: Option<PathBuf>,
    format: OutputFormat,
    no_mic: bool,
    minimized: bool,
    test_reminder: bool,
    test_update: bool,
    cleanup_old: Option<PathBuf>,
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
        test_update: false,
        cleanup_old: None,
    };
    let mut format_explicit = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => parsed.version = true,
            "--no-mic" => parsed.no_mic = true,
            "--minimized" => parsed.minimized = true,
            "--test-reminder" => parsed.test_reminder = true,
            "--test-update" => parsed.test_update = true,
            "--cleanup-old" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow!("--cleanup-old 需要一个文件路径参数"))?;
                parsed.cleanup_old = Some(PathBuf::from(val));
            }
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
        output_selection: DeviceSelection::FollowDefault,
        input_selection: DeviceSelection::FollowDefault,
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
    if let Some(write_err) = res.write_error {
        return Err(anyhow!("录音写入发生错误：{write_err}"));
    }
    Ok(())
}

#[derive(Default)]
struct WindowCoordinator {
    main_window: Option<WindowHandle<RecorderView>>,
    opening_main: bool,
    compact_window: Option<WindowHandle<CompactRecorderView>>,
    opening_compact: bool,
    reminder_window: Option<WindowHandle<ReminderCardView>>,
    opening_reminder: bool,
    update_card_window: Option<WindowHandle<UpdateCardView>>,
    opening_update_card: bool,
    has_tray: bool,
}

fn open_or_focus_main_window(
    store: &Entity<RecorderStore>,
    coord: &Rc<RefCell<WindowCoordinator>>,
    cx: &mut App,
) {
    // 恢复完整主窗口时自动关闭迷你控制条与右下角更新卡片，保持单一控制界面避免状态重复
    let (old_compact, old_update_card) = {
        let mut c = coord.borrow_mut();
        (c.compact_window.take(), c.update_card_window.take())
    };
    if let Some(old_compact) = old_compact {
        let store_for_save = store.clone();
        let _ = old_compact.update(cx, |_, window, cx| {
            let origin = window.window_bounds().get_bounds().origin;
            let pos = (f32::from(origin.x).round() as i32, f32::from(origin.y).round() as i32);
            store_for_save.update(cx, |s, _| s.set_compact_pos(pos, true));
            window.remove_window();
        });
    }
    if let Some(old_update_card) = old_update_card {
        let _ = old_update_card.update(cx, |_, window, _| {
            window.remove_window();
        });
    }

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
        let store_for_compact = store_clone.clone();
        let coord_for_compact = Rc::clone(&coord_for_build);
        let on_enter_compact: Rc<dyn Fn(&mut gpui::Window, &mut App)> =
            Rc::new(move |win, cx| {
                open_compact_recorder_window(&store_for_compact, &coord_for_compact, cx);
                win.remove_window();
            });
        let view = cx.new(|cx| RecorderView::new(store_clone.clone(), on_enter_compact, window, cx));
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

        // 关闭按钮（X）：按 A6 决策（待保存态有托盘收起、无托盘保持打开，不因点击 X 误删待保存录音）
        let coord_for_close = Rc::clone(&coord_for_build);
        let store_for_close = store_clone.clone();
        window.on_window_should_close(cx, move |_, cx| {
            let has_tray = coord_for_close.borrow().has_tray;
            let decision = {
                let s = store_for_close.read(cx);
                decide_main_window_close(
                    has_tray,
                    s.close_to_tray,
                    s.is_recording(),
                    s.has_pending(),
                )
            };
            match decision {
                WindowCloseDecision::KeepOpen => false,
                WindowCloseDecision::HideToTray => {
                    coord_for_close.borrow_mut().main_window = None;
                    true
                }
                WindowCloseDecision::QuitApp => {
                    coord_for_close.borrow_mut().main_window = None;
                    cx.quit();
                    true
                }
            }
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

fn open_compact_recorder_window(
    store: &Entity<RecorderStore>,
    coord: &Rc<RefCell<WindowCoordinator>>,
    cx: &mut App,
) {
    if coord.borrow().compact_window.is_some() {
        return;
    }
    {
        let mut c = coord.borrow_mut();
        if c.opening_compact {
            return;
        }
        c.opening_compact = true;
    }

    // 迷你窗口默认以置顶浮窗启动，同步恢复 store 标志
    store.update(cx, |s, cx| s.set_compact_always_on_top(true, cx));

    let primary_visible = cx
        .primary_display()
        .map(|d| d.visible_bounds())
        .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(720.0))));
    let primary_rect = RectF {
        x: f32::from(primary_visible.origin.x),
        y: f32::from(primary_visible.origin.y),
        width: f32::from(primary_visible.size.width),
        height: f32::from(primary_visible.size.height),
    };
    let display_rects: Vec<RectF> = cx
        .displays()
        .into_iter()
        .map(|d| {
            let b = d.visible_bounds();
            RectF {
                x: f32::from(b.origin.x),
                y: f32::from(b.origin.y),
                width: f32::from(b.size.width),
                height: f32::from(b.size.height),
            }
        })
        .collect();
    let saved_pos = store.read(cx).compact_pos;
    let (ox, oy) = resolve_compact_origin(
        saved_pos,
        (COMPACT_WINDOW_WIDTH, COMPACT_WINDOW_HEIGHT),
        &display_rects,
        primary_rect,
        COMPACT_SCREEN_MARGIN,
    );
    let compact_size = size(px(COMPACT_WINDOW_WIDTH), px(COMPACT_WINDOW_HEIGHT));
    let origin = point(px(ox), px(oy));

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, compact_size))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };

    let store_clone = store.clone();
    let coord_for_build = Rc::clone(coord);
    let coord_for_done = Rc::clone(coord);
    let open_task = cx.open_window(options, move |window, cx| {
        let coord_for_close = Rc::clone(&coord_for_build);
        let store_for_close = store_clone.clone();
        window.on_window_should_close(cx, move |window, cx| {
            let origin = window.window_bounds().get_bounds().origin;
            let pos = (
                f32::from(origin.x).round() as i32,
                f32::from(origin.y).round() as i32,
            );
            store_for_close.update(cx, |s, _| s.set_compact_pos(pos, true));
            coord_for_close.borrow_mut().compact_window = None;
            true
        });
        let store_for_expand = store_clone.clone();
        let coord_for_expand = Rc::clone(&coord_for_build);
        let on_expand_main: Rc<dyn Fn(&mut gpui::Window, &mut App)> = Rc::new(move |win, cx| {
            let origin = win.window_bounds().get_bounds().origin;
            let pos = (
                f32::from(origin.x).round() as i32,
                f32::from(origin.y).round() as i32,
            );
            store_for_expand.update(cx, |s, _| s.set_compact_pos(pos, true));
            open_or_focus_main_window(&store_for_expand, &coord_for_expand, cx);
            win.remove_window();
        });
        cx.new(|cx| new_compact_view(store_clone, on_expand_main, window, cx))
    });

    cx.spawn(async move |_cx| {
        let res = open_task.await;
        let mut c = coord_for_done.borrow_mut();
        c.opening_compact = false;
        if let Ok(handle) = res {
            c.compact_window = Some(handle);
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

    // 若已有旧提醒卡片或更新卡片，先取出并释放借用后再关闭，避免右下角叠窗
    let (old, old_update) = {
        let mut c = coord.borrow_mut();
        (c.reminder_window.take(), c.update_card_window.take())
    };
    if let Some(old) = old {
        let _ = old.update(cx, |_, window, _| {
            window.remove_window();
        });
    }
    if let Some(old_update) = old_update {
        let _ = old_update.update(cx, |_, window, _| {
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

fn show_update_reminder_card(
    store: &Entity<RecorderStore>,
    coord: &Rc<RefCell<WindowCoordinator>>,
    release: ReleaseInfo,
    cx: &mut App,
) {
    // 仅在托盘静默驻留（无主窗口/迷你条/会议提醒）且空闲未跳过时弹出右下角卡片
    {
        let c = coord.borrow();
        if c.main_window.is_some()
            || c.opening_main
            || c.compact_window.is_some()
            || c.opening_compact
            || c.reminder_window.is_some()
            || c.opening_reminder
            || c.opening_update_card
        {
            return;
        }
    }
    if !store.read(cx).should_show_update_popup(&release.version) {
        return;
    }

    let old = {
        let mut c = coord.borrow_mut();
        c.opening_update_card = true;
        c.update_card_window.take()
    };
    if let Some(old) = old {
        let _ = old.update(cx, |_, window, _| {
            window.remove_window();
        });
    }

    let ver_for_mark = release.version.clone();
    store.update(cx, |s, _| s.mark_update_prompted(&ver_for_mark));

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
            coord_for_close.borrow_mut().update_card_window = None;
            true
        });

        let store_for_start = store_clone.clone();
        let coord_for_start = Rc::clone(&coord_for_build);
        let on_start_update: Rc<dyn Fn(&mut gpui::Window, &mut App)> = Rc::new(move |win, cx| {
            win.remove_window();
            open_or_focus_main_window(&store_for_start, &coord_for_start, cx);
            store_for_start.update(cx, |s, cx| s.start_update(cx));
        });

        cx.new(|cx| UpdateCardView::new(store_clone, release, on_start_update, window, cx))
    });

    cx.spawn(async move |cx| {
        let res = open_task.await;
        if let Ok(handle) = res {
            let still_ok = cx.update(|cx| {
                let s = store_for_done.read(cx);
                let c = coord_for_done.borrow();
                !s.is_recording()
                    && !s.has_pending()
                    && c.main_window.is_none()
                    && c.reminder_window.is_none()
            });
            if !still_ok {
                coord_for_done.borrow_mut().opening_update_card = false;
                let _ = cx.update(|cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
                return;
            }
            let mut c = coord_for_done.borrow_mut();
            c.opening_update_card = false;
            c.update_card_window = Some(handle);
        } else {
            coord_for_done.borrow_mut().opening_update_card = false;
        }
    })
    .detach();
}

fn close_all_windows(coord: &Rc<RefCell<WindowCoordinator>>, cx: &mut App) {
    let (upd, rem, compact, main) = {
        let mut c = coord.borrow_mut();
        (
            c.update_card_window.take(),
            c.reminder_window.take(),
            c.compact_window.take(),
            c.main_window.take(),
        )
    };
    if let Some(w) = upd {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
    if let Some(w) = rem {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
    if let Some(w) = compact {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
    if let Some(w) = main {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
}

fn perform_update_restart(
    staged_path: PathBuf,
    store: &Entity<RecorderStore>,
    coord: &Rc<RefCell<WindowCoordinator>>,
    single_instance: &Rc<RefCell<Option<SingleInstanceGuard>>>,
    meeting_watcher: &Option<Arc<Mutex<MeetingWatcherHandle>>>,
    tray_handle: &Option<Arc<Mutex<TrayHandle>>>,
    cx: &mut App,
) -> bool {
    if store.read(cx).is_recording() || store.read(cx).has_pending() {
        return false;
    }

    let current_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            store.update(cx, |s, cx| {
                s.report_restart_error(format!("无法定位当前程序路径：{err}"), cx);
            });
            return false;
        }
    };

    let old_path = match swap_executable_in_place(&current_exe, &staged_path) {
        Ok(old) => old,
        Err(err) => {
            store.update(cx, |s, cx| {
                s.report_restart_error(format!("替换新版本失败：{err}"), cx);
            });
            return false;
        }
    };

    // 释放单实例互斥锁后再拉起新进程，避免新进程误判已有运行实例而提前退出
    let _ = single_instance.borrow_mut().take();

    let spawn_res = std::process::Command::new(&current_exe)
        .arg("--cleanup-old")
        .arg(&old_path)
        .spawn();

    if let Err(err) = spawn_res {
        rollback_executable_swap(&current_exe, &old_path);
        if let Ok(Some(guard)) = acquire_single_instance_with_retry(false, Duration::ZERO) {
            *single_instance.borrow_mut() = Some(guard);
        }
        store.update(cx, |s, cx| {
            s.report_restart_error(format!("启动新版本失败（已回滚旧版本）：{err}"), cx);
        });
        return false;
    }

    close_all_windows(coord, cx);
    if let Some(w) = meeting_watcher.as_ref()
        && let Ok(mut guard) = w.lock()
    {
        guard.shutdown();
    }
    if let Some(t) = tray_handle.as_ref()
        && let Ok(mut guard) = t.lock()
    {
        guard.shutdown();
    }
    cx.quit();
    true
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

    // 单实例保护：自更新重启的新进程等待最多 3 秒待旧进程释放互斥锁；常规重复启动则唤醒已有主窗口并退出
    let single_instance_retry = if cli.cleanup_old.is_some() {
        Duration::from_secs(3)
    } else {
        Duration::ZERO
    };
    let single_instance_guard =
        match acquire_single_instance_with_retry(!cli.minimized, single_instance_retry)? {
            Some(guard) => guard,
            None => return Ok(()),
        };

    // 后台清理上次更新遗留的 `.exe.old` 备份文件
    spawn_cleanup_old_thread(cli.cleanup_old);

    let start_minimized = cli.minimized;
    let test_reminder = cli.test_reminder;
    let test_update = cli.test_update;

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
            let single_instance = Rc::new(RefCell::new(Some(single_instance_guard)));
            // 同步 Windows 系统「减少动态效果」辅助功能偏好（支持测试用 WAR_REDUCE_MOTION=1 覆盖）
            let force_reduce_motion = std::env::var_os("WAR_REDUCE_MOTION")
                .is_some_and(|v| v == "1");
            cx.set_reduce_motion(is_system_reduce_motion_enabled() || force_reduce_motion);

            let store = cx.new(RecorderStore::new);
            let coord = Rc::new(RefCell::new(WindowCoordinator::default()));

            // 统一监听所有窗口关闭事件（含 X、最小化、顶栏「托盘」按钮 remove_window、迷你模式与提醒卡片）
            let coord_for_closed = Rc::clone(&coord);
            cx.on_window_closed(move |_cx, closed_id| {
                let mut c = coord_for_closed.borrow_mut();
                if c.main_window
                    .is_some_and(|h| h.window_id() == closed_id)
                {
                    c.main_window = None;
                }
                if c.compact_window
                    .is_some_and(|h| h.window_id() == closed_id)
                {
                    c.compact_window = None;
                }
                if c.reminder_window
                    .is_some_and(|h| h.window_id() == closed_id)
                {
                    c.reminder_window = None;
                }
                if c.update_card_window
                    .is_some_and(|h| h.window_id() == closed_id)
                {
                    c.update_card_window = None;
                }
            })
            .detach();

            let (tray_tx, tray_rx) = std::sync::mpsc::channel::<TrayCommand>();
            let (meeting_tx, meeting_rx) = std::sync::mpsc::channel::<MeetingEvent>();
            let (update_avail_tx, update_avail_rx) = std::sync::mpsc::channel::<ReleaseInfo>();
            let (update_restart_tx, update_restart_rx) = std::sync::mpsc::channel::<PathBuf>();
            let shutdown_done = Arc::new((Mutex::new(false), Condvar::new()));

            // 后台录制中途异常中断时自动拉起主窗口，避免静默进入 pending_save 后被误删；同时接入更新通知与重启回调
            let wake_tx = tray_tx.clone();
            store.update(cx, |s, _| {
                s.set_unexpected_stop_callback(Arc::new(move || {
                    let _ = wake_tx.send(TrayCommand::ShowMainWindow);
                }));
                s.set_update_callbacks(
                    Arc::new(move |rel| {
                        let _ = update_avail_tx.send(rel);
                    }),
                    Arc::new(move |staged| {
                        let _ = update_restart_tx.send(staged);
                    }),
                );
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

            // 开发/自检辅助：--test-update 注入模拟新版本；常态下延迟 4 秒静默检查并每 24 小时复查
            let store_for_update = store.clone();
            cx.spawn(async move |cx| {
                if test_update {
                    cx.background_executor()
                        .timer(Duration::from_millis(450))
                        .await;
                    let _ = cx.update(|cx| {
                        store_for_update.update(cx, |s, cx| s.inject_mock_update(cx));
                    });
                    return;
                }
                cx.background_executor()
                    .timer(AUTO_UPDATE_INITIAL_DELAY)
                    .await;
                loop {
                    let ok = cx.update(|cx| {
                        store_for_update.update(cx, |s, cx| s.check_for_updates(false, cx));
                        true
                    });
                    if !ok {
                        break;
                    }
                    cx.background_executor().timer(AUTO_UPDATE_INTERVAL).await;
                }
            })
            .detach();

            // 轻量前台事件桥接：消费托盘命令、会议开始事件与更新提醒/重启事件
            let store_for_loop = store.clone();
            let coord_for_loop = Rc::clone(&coord);
            let shutdown_done_for_loop = Arc::clone(&shutdown_done);
            let single_instance_for_loop = Rc::clone(&single_instance);
            let watcher_for_loop = meeting_watcher.clone();
            let tray_for_loop = tray_handle.clone();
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
                    let mut update_releases = Vec::new();
                    while let Ok(rel) = update_avail_rx.try_recv() {
                        update_releases.push(rel);
                    }
                    let mut update_restarts = Vec::new();
                    while let Ok(staged) = update_restart_rx.try_recv() {
                        update_restarts.push(staged);
                    }

                    if tray_cmds.is_empty()
                        && meeting_events.is_empty()
                        && update_releases.is_empty()
                        && update_restarts.is_empty()
                    {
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
                                    TrayCommand::CheckForUpdates => {
                                        open_or_focus_main_window(
                                            &store_for_loop,
                                            &coord_for_loop,
                                            cx,
                                        );
                                        store_for_loop
                                            .update(cx, |s, cx| s.check_for_updates(true, cx));
                                    }
                                    TrayCommand::StartUpdateFromTray => {
                                        open_or_focus_main_window(
                                            &store_for_loop,
                                            &coord_for_loop,
                                            cx,
                                        );
                                        store_for_loop.update(cx, |s, cx| s.start_update(cx));
                                    }
                                    TrayCommand::QuitApp => {
                                        close_all_windows(&coord_for_loop, cx);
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

                            if let Some(staged_path) = update_restarts.into_iter().last()
                                && perform_update_restart(
                                    staged_path,
                                    &store_for_loop,
                                    &coord_for_loop,
                                    &single_instance_for_loop,
                                    &watcher_for_loop,
                                    &tray_for_loop,
                                    cx,
                                )
                            {
                                return false;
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
                            } else if let Some(rel) = update_releases.into_iter().last() {
                                show_update_reminder_card(
                                    &store_for_loop,
                                    &coord_for_loop,
                                    rel,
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
