#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod platform;
mod ui;

use anyhow::{Context as _, Result, anyhow};
use audio::{ActiveRecording, OutputFormat, RecordingConfig};
use gpui::{
    App, AppContext as _, Bounds, QuitMode, TaskExt as _, TitlebarOptions, WindowBounds,
    WindowOptions, px, size,
};
use gpui_platform::application;
use platform::{format_hms, format_size};
use std::path::PathBuf;
use std::time::Duration;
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
}

fn parse_cli_args() -> Result<CliArgs> {
    let mut parsed = CliArgs {
        version: false,
        duration: None,
        output: None,
        format: OutputFormat::Mp3,
        no_mic: false,
    };

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => parsed.version = true,
            "--no-mic" => parsed.no_mic = true,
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
            }
            other => return Err(anyhow!("未知参数：{other}")),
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

fn main() -> Result<()> {
    let cli = parse_cli_args()?;
    if cli.version {
        println!("win-audio-recorder-gui {VERSION}");
        return Ok(());
    }
    if cli.duration.is_some() {
        return run_headless_duration(cli);
    }

    application()
        .with_assets(EmbeddedAssets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            let bounds = Bounds::centered(
                None,
                size(px(DEFAULT_WINDOW_WIDTH), px(INITIAL_WINDOW_HEIGHT)),
                cx,
            );
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
                titlebar: Some(TitlebarOptions {
                    title: Some("录制电脑音频 — Win Audio Recorder".into()),
                    ..Default::default()
                }),
                is_resizable: true,
                is_minimizable: true,
                ..Default::default()
            };

            cx.open_window(options, |window, cx| {
                let view = cx.new(RecorderView::new);
                let focus_handle = view.read(cx).focus_handle.clone();
                focus_handle.focus(window, cx);

                let view_for_close = view.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    view_for_close.update(cx, |v, cx| {
                        v.handle_window_close(cx);
                    });
                    true
                });

                view
            })
            .detach_and_log_err(cx);

            cx.activate(true);
        });

    Ok(())
}
