# win-audio-recorder 项目开发与发布规范（仅本项目适用）

> **作用域**：本文件仅适用于 `win-audio-recorder` 仓库（Windows x64 / ARM64 WASAPI Loopback + 麦克风会议录音工具，含根目录 Python CLI 与 `gui/` Rust + GPUI 原生桌面端），不覆盖用户全局规则或其它项目。

## 1. 硬性约束与工程红线

- **双端共存隔离**：根目录 Python CLI（`record_audio.py`）与 `gui/` Rust + GPUI 桌面应用独立维护。改动 `gui/` 时不得破坏根目录 Python 脚本、`tests/test_record_audio.py` 或 CI 中的 CLI 打包任务。
- **零外部 UI 组件库与洁净依赖**：`gui/` 直接基于 `gpui 0.3.0` + `gpui_platform 0.3.0` 构建，图标采用纯内存 SVG（`EmbeddedAssets`）与 Windows SDK `rc.exe` 编译的 `.ico` 资源。**严禁**将临时兼容补丁目录或 `[patch.crates-io]` 写入仓库内的 `gui/Cargo.toml` 或 `gui/Cargo.lock`；提交前必须确保 `gui/Cargo.lock` 无任何本地路径引用。
- **录音数据安全边界**：
  - GUI 录音期间必须流式写入系统临时目录（`%TEMP%\win-audio-recorder\pending_*`，文件名携带原始时间戳与可选会议标签），禁止将长录音全量缓存在内存中，也不在用户确认前污染保存目录（默认 `Documents\Recordings\`，支持在 `settings.ini` 中配置自定义目录）。
  - 停录后进入待保存确认态，由用户显式选择「保存录音 (`Enter`)」或「不保存」；≥ 30 秒录音点击「不保存」需 3 秒内二次点击确认；`Esc` 仅用于 2 秒双按停录，**禁止**映射为丢弃录音。只有经用户显式确认的丢弃才允许删除录音文件。
  - 确认保存与崩溃恢复必须通过 `move_file_safe`（同卷 `rename`，跨卷 `copy` + 删除源文件，失败时保留暂存文件不丢失）；自定义保存目录不可用时保留暂存文件并提示重试或保存到默认目录，**禁止**静默切换目录。
  - 点击主窗口关闭（`X`）、最小化（`_`）或顶栏「托盘」按钮收起到系统托盘后台驻留，不中断进行中的录音；待保存确认态点击 `X` 时有托盘则收起托盘、无托盘则保持窗口打开。通过托盘右键「退出程序」、系统关机/注销或 `on_app_quit` 真正退出时，若录音进行中必须自动停止、刷盘并落盘保存至当前保存目录（保存失败则保留暂存文件）；若处于「待保存确认」态则**保留**暂存文件供下次启动通过未保存恢复条恢复（不删除也不静默自动保存）。
  - 启动时持有单实例锁后自动扫描 `%TEMP%\win-audio-recorder\pending_*.mp3/.wav` 遗留非空文件（排除当前会话文件），提供恢复保存（WAV 保存前自动修复 RIFF/data 头长度，失败保留原文件）或二次点击确认丢弃。
  - `--duration` 无头命令行模式保持直接写入目标路径（默认仍为 `Documents\Recordings\`），写入出错时返回非零退出码，用于自动化测试与脚本调用。
- **UI 视觉与自适应规范**：
  - 保持 Teenage Engineering（TP-7 / OP-1 Field）工业硬件风格：默认 **Field 拉丝铝亮色**（`#ECEBE6` / `#E2E1DB` / `#141518` OLED / `#CFCFC8` 1px 线），支持一键切换 **Obsidian 炭黑暗色**（`#16171A` / `#1E2025` / `#0E0F12` / `#2B2E36`）；唯一高饱和强调色为信号橘红 `#FF4D00`。
  - 时间码、文件大小、格式码、电平读数与键帽提示使用 `Cascadia Mono` 并开启 OpenType `tnum` 等宽数字；交互小图标统一使用内置线性 SVG，不使用裸 Unicode 符号替代。
  - 保留 `on_children_prepainted` 窗口高度自适应机制（受显示器 `visible_bounds()` 限制，且仅在内容高度变化时触发，不干扰用户手动拖拽、最大化或全屏）。
- **Git 提交与推送边界**：提交与推送使用仓库局部 `-c user.name` / `-c user.email`（`saladfinger123 <110531235+saladfinger123@users.noreply.github.com>`）及 `git -c "credential.helper=!gh auth git-credential"`，不修改用户全局 `~/.gitconfig`。

## 2. 目录结构与模块映射

| 路径 | 角色与职责 |
| --- | --- |
| `record_audio.py` | Python CLI 主程序（WASAPI Loopback + 麦克风混录、MP3/WAV 输出、双按 Esc、剪贴板与定位） |
| `tests/test_record_audio.py` | Python CLI 单元测试（7 项） |
| `pyproject.toml` / `uv.lock` | Python 依赖与锁定文件（Python `>=3.11,<3.14`，`soundcard` / `soundfile` / `numpy`） |
| `install.ps1` | CLI 桌面快捷方式安装脚本 |
| `gui/Cargo.toml` / `gui/Cargo.lock` | Rust + GPUI 应用清单与锁文件（`gpui 0.3.0`、`wasapi 0.28.0`、`mp3lame-encoder 0.3.0`、`hound 3.5.1`、`windows 0.62`） |
| `gui/build.rs` | Windows 构建脚本：定位 Windows SDK `rc.exe` 编译 `assets/app.rc` 并以 `cargo:rustc-link-arg-bins` 嵌入 `.exe` |
| `gui/assets/app.rc` / `app.ico` / `app-recording.ico` / `app-icon.png` | Win32 图标资源定义（ID `1` 常规态、ID `2` 录制红点态）、7 档分辨率（16–256px）`.ico` 与 512px 透明圆角母版 |
| `gui/src/main.rs` | 入口：CLI 参数解析（`--version` / `--duration` / `--format` / `--output` / `--no-mic` / `--minimized` / `--test-reminder`）、单实例互斥、`QuitMode::Explicit` 后台常驻、主窗口与提醒卡片协调器 |
| `gui/src/state.rs` | `App` 级持久化共享状态 `RecorderStore`（解耦主窗口与录音/设备/设置生命周期）、托盘状态同步与退出落盘兜底 |
| `gui/src/tray.rs` | Win32 原生系统托盘线程（`Shell_NotifyIconW`、`TaskbarCreated` 重建、`TrackPopupMenuEx` 右键菜单、录制红点图标与悬停计时更新） |
| `gui/src/meeting.rs` | 后台 WASAPI 活跃音频会话监测（全采集端点 + 专用会议软件播放/窗口兜底、浏览器会议标题校验、`MeetingTracker` 防抖冷却状态机） |
| `gui/src/reminder.rs` | TE 工业风右下角浮窗提醒卡片（`WindowKind::PopUp`、`focus: false` 置顶不抢焦点、一键开始录制短暂确认反馈与悬停暂停倒计时） |
| `gui/src/audio.rs` | WASAPI 设备枚举（独立 MTA 线程）、双路采集与流断开 10s 重连/麦克风降级重试、跟随系统默认设备轮询、线性重采样、实时混音、LAME MP3 48kHz / WAV 16kHz 流式编码、写入失败封包兜底、48 柱波形与双路电平指标 |
| `gui/src/platform.rs` | `SHGetKnownFolderPath`（默认 `Documents\Recordings`）、带会议标签的暂存/输出路径、遗留录音发现与 WAV 头修复、`check_dir_writable`、`move_file_safe`、`explorer.exe` 打开/选中、双按 `Esc`、危险删除二次确认状态机、迷你条多屏坐标钳制、`AppSettings` 配置持久化、单实例互斥与开机自启注册表 |
| `gui/src/ui/` | 模块化 TE 双主题 WCAG AA 对比度色板（`tokens.rs`）、24 枚纯内存线性 SVG `EmbeddedAssets`（`icons.rs`）、OLED 遥测屏/滚动时间码与 24 段 LED 电平表（`display.rs`）、状态驱动动效时间轴/24 粒子火花/亚像素余辉波形/声控光环与画布原语（`fx.rs`）、物理圆形录音键与主窗口（`mod.rs`，含遗留恢复横幅、保存目录切换、Tab 焦点导航与焦点环）、迷你置顶控制条（`compact.rs`，含位置记忆、底边声控光带与异常告警指示）、交互控件（`components.rs`）与物理动效常量/弹道模型（`motion.rs`） |
| `gui/src/updater.rs` | 原生 `WinHTTP` 自动更新检查（API + 限流重定向降级）、流式下载、单遍 SHA-256 校验、NTFS 原地 `.exe` 交换与旧版 `.old` 清理 |
| `.github/workflows/release.yml` | GitHub Actions 双架构构建与 Release 发布流水线（`windows-latest` x64 + `windows-11-arm` ARM64） |
| `README.md` / `gui/README.md` | 仓库总览与 Rust GUI 专项说明 |

## 3. 本地验证与构建命令（Windows PowerShell 5.1）

### Python CLI 单元测试
```powershell
uv run --python 3.13 --with soundcard --with soundfile --with numpy python -m unittest discover -s tests -v
```

### Rust GUI 测试与发布构建
`gpui 0.3.0` 要求 Rust `>= 1.100` 及 MSVC + Windows SDK（含 `rc.exe`）：

```powershell
# 若当前正在运行 GUI，先结束进程释放 target\release\win-audio-recorder-gui.exe 文件锁
Get-Process -Name "win-audio-recorder-gui" -ErrorAction SilentlyContinue | Stop-Process -Force

Set-Location gui
cargo test --locked
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --release --locked
```

### 实机硬件冒烟测试
```powershell
$exe = ".\gui\target\release\win-audio-recorder-gui.exe"
& $exe --version
& $exe --duration 1.5 --format mp3 --output "$env:TEMP\war_smoke.mp3"
& $exe --duration 1.5 --format wav --output "$env:TEMP\war_smoke.wav"
Remove-Item "$env:TEMP\war_smoke.mp3", "$env:TEMP\war_smoke.wav" -Force -ErrorAction SilentlyContinue
```

## 4. 双架构发布流程（Windows x64 & ARM64）

1. **版本同步**：更新 `gui/Cargo.toml` 的 `version` 并同步刷新 `gui/Cargo.lock`（确保无临时补丁路径），同步更新 `README.md` / `gui/README.md`（如有变更）。
2. **本地预检**：跑通 Python 7 项单测与 Rust 全部单测（55 项通过，1 项联机测试默认 ignored）；核验 `git status --short` 无临时产物或未忽略目录。
3. **打标推送触发 CI**：推送 `main` 并推送 `vX.Y.Z` 附注标签，`.github/workflows/release.yml` 自动并行构建 4 份原生单文件二进制并生成 `SHA256SUMS.txt` 发布至 GitHub Releases：
   - `win-audio-recorder-gui-win-x64.exe`（`x86_64-pc-windows-msvc`）
   - `win-audio-recorder-gui-win-arm64.exe`（`aarch64-pc-windows-msvc`）
   - `win-audio-recorder-win-x64.exe`
   - `win-audio-recorder-win-arm64.exe`
   - `SHA256SUMS.txt`
4. **发布验收**：使用 `gh run watch` 等待全部 5 个 Job（`Build CLI/GUI (x64/arm64)` + `Publish GitHub Release`）成功，并用 `gh release view vX.Y.Z` 核对产物列表与非草稿状态。

## 5. 高频避坑清单

- **Rust 工具链版本门槛**：`gpui 0.3.0` / `gpui-macros 0.3.0` 使用 `str::trim_prefix` 与 `std::mem::DropGuard`（需 Rust `>= 1.100`）。GitHub Actions 通过 `dtolnay/rust-toolchain@stable` 自动满足；若本机工具链低于 `1.100`，优先 `rustup update stable`，切勿把补丁源码提交进仓库。
- **GPUI Windows 窗口图标资源 ID**：`gpui_platform_windows 0.3.0` 的 `load_icon()` 固定通过 `LoadImageW(..., PCWSTR(1), IMAGE_ICON, ...)` 加载图标，因此 `gui/assets/app.rc` 必须保持整数 ID `1 ICON "app.ico"`，改名或改为字符串 ID 会导致标题栏/任务栏图标回退默认。
- **`gpui::svg()` 渲染要求**：调用 `svg().path(...)` 时必须链式设置 `.text_color(...)` 才会着色绘制；内置 SVG 源码统一使用显式 `stroke="#000" fill="none"` 以确保 `usvg`/`resvg` 稳定解析。
- **窗口高度自适应防抖**：在 `.overflow_y_scroll()` 内用 `.flex_none()` 包裹实际内容并挂载 `on_children_prepainted`；状态缓存使用 `Rc<Cell<Option<f32>>>` 而非在 prepaint 回调内调用 `WeakEntity::update`，避免 20Hz 波形刷新时产生实体重入与 DPI 舍入震荡。入场位移类动效（如待保存卡片、保存回执、M8 路由/设备错峰列表）统一使用默认 `Position::Relative` 的 `.top(px(...))` 视觉偏移而非修改 `.mt()`/`.pt()`，避免触发布局高度逐帧抖动。
- **GPUI Canvas 动效与 CPU/帧率约束**：`gpui::canvas` 效果层不设 `.id()` 与鼠标事件以保持非交互；亚像素滚动波形通过 `window.with_content_mask` 裁剪；多线段声控光环按透明度分桶合批（最多 4 次 `PathBuilder` 构图）降低 CPU 开销；主窗口与迷你条动画帧必须经 `request_fx_frame` 跟随垂直同步（`on_next_frame` + `fx_frame_due` 门限），不要用 `timer()` 循环驱动（与刷新率错相会掉帧抖动）；须显式检查 `cx.reduce_motion()` 与 `window.visibility().is_visible()`，并严格在待机/收敛/隐藏后停止续订。GPUI 默认将失焦窗口限制为 30fps（`inactive_frame_interval`），测帧率与 CPU 时须区分窗口是否有焦点。
- **WASAPI 与 COM 隔离**：设备枚举与采集必须在独立 MTA 线程执行，避免干扰 UI 线程 STA/COM 状态；按设备原生声道打开流，驱动拒绝 `autoconvert` 时自动回退原生 `MixFormat` 并执行软件线性重采样。
- **GPUI `tab_index` 鼠标按下抢焦点陷阱**：带 `tab_index` 的控件默认会在 `MouseDownEvent` 冒泡阶段自动夺取焦点；必须在主窗口根容器通过 `capture_any_mouse_down` 保持根焦点并调用 `window.prevent_default()` 抑制子控件鼠标抢焦点，同时在录音状态切换及聚焦控件卸载后归还根焦点，防止鼠标点击后按 `Enter`/`Space` 误停录或无法保存。
- **Windows 耳机 Sidetone 现象**：部分会议耳机（如 Jabra）在麦克风激活时硬件自动开启侧音回放，并非本软件开启了耳返，排查或答疑时注意区分。
