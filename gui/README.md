# win-audio-recorder GUI (Rust + GPUI)

[![Latest Release](https://img.shields.io/github/v/release/saladfinger123/win-audio-recorder?style=for-the-badge&label=VERSION&color=FF4D00)](https://github.com/saladfinger123/win-audio-recorder/releases/latest)
[![下载 GUI 版 Windows x64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_GUI_%E7%89%88-Windows_x64-FF4D00?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-x64.exe)
[![下载 GUI 版 Windows ARM64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_GUI_%E7%89%88-Windows_ARM64-18181B?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-arm64.exe)

基于 Rust 与 [GPUI](https://crates.io/crates/gpui) 实现的原生 Windows（x64 / ARM64）桌面图形界面（独立置于 `gui/` 目录，与根目录 Python CLI 共存，当前版本 `v1.3.0`）。

## 功能特性

- **工业硬件风双主题**：默认 **Field 拉丝铝亮色机身**，顶栏支持一键切换 **Obsidian 炭黑暗色机身**（均满足 WCAG AA 对比度），内置 18 枚纯内存线性 SVG 图标与嵌入式 Win32 双态多分辨率应用图标（常规态 / 红点录制态）。
- **凹陷式 OLED 遥测视窗**：等宽数字（`tnum`）`HH:MM:SS` 主时间码、实时文件大小、25Hz 节拍 48 柱镜像对称声波以及带快起慢落与峰值保持的 `SYS` / `MIC` 双路 24 段式 LED 电平表。
- **后台常驻与系统托盘**：
  - 点击主窗口关闭（`X`）、最小化（`_`）或顶栏「托盘」按钮，窗口收起到系统托盘后台驻留，不中断正在进行的录音或会议监听。
  - 托盘图标在录制中自动切换为信号橘红小红点态并实时更新悬停计时；左键点击托盘或再次双击 `.exe`（单实例保护）可直接唤醒主窗口；右键菜单支持开始/停止录音、会议自动提醒开关、开机自启开关（默认关闭，静默启动到托盘）与安全退出。
- **会议开始自动提醒与一键录制**：
  - 后台低开销监听 WASAPI 活跃音频会话，支持 Zoom、Microsoft Teams、腾讯会议 / VooV、飞书、钉钉、企业微信、Webex、Slack、Discord 及 Chrome / Edge / Firefox 网页会议（含防抖与同场会议冷却，避免大厅挂机误报）。
  - 检测到会议开始时，在右下角弹出置顶但不抢占焦点的 TE 风格卡片；点击「一键开始录制」短暂提示「已开始后台录制」后自动收起，静默在后台开始录音并点亮托盘红点，落盘文件名自动附加会议来源标签（如 `YYYYMMDD_HHMM_腾讯会议.mp3`）。
- **原生 WASAPI 双路混录与双格式编码**：
  - 默认自动跟随系统当前默认输出与麦克风设备（开录前自动刷新，热插拔耳机或失效设备自动回落），同步采集并实时混音；支持硬件拨动式麦克风开关、40ms 抖动预缓冲、系统休眠空白跳过与跨包连续重采样。
  - `MP3 · 48K`（内置 LAME 流式编码）与 `WAV · 16K`（16-bit PCM 单声道）一键切换。
- **自动更新提醒与一键原地更新**：
  - 启动延迟静默检查 + 后台每 24 小时检查 GitHub Releases（按架构自动匹配 `x64` / `arm64`，匿名 API 限流时自动降级为网页重定向检测）；支持主界面底部与托盘右键手动检查更新。
  - 发现新版本时，主界面显示紧凑更新横幅，程序静默驻留托盘时在右下角弹出无焦点 TE 风格提醒卡片；点击「一键更新」通过原生 `WinHTTP`（自动继承系统代理）流式下载、强制校验 `SHA256SUMS.txt` 与 PE 文件头后原地安全交换重启，并保留快捷方式与开机自启路径（录音中或待保存确认态自动禁止中断重启）。
- **窗口高度自适应与防误触保存确认**：
  - 按内容实际高度自动贴合窗口（受显示器工作区约束，不干扰手动拖拽与最大化）。
  - 录音期间流式写入系统临时目录；`2` 秒内连按两次 `Esc` 停止（屏蔽长按连发）后由用户明确选择「保存录音 (`Enter`)」或「不保存」（`Esc` 不会误触发丢弃）；后台录制中途设备断开自动拉起主窗口提醒，托盘退出或 Windows 关机/注销时自动刷盘落盘至 `Documents\Recordings\`。

## 快捷键

| 阶段 | 按键 | 作用 |
| --- | --- | --- |
| 待机 | `Enter` | 开始录音 |
| 待机 / 待保存 | `R` | 刷新系统音频设备列表 |
| 录音中 | 2 秒内连按两次 `Esc` | 停止录音进入保存确认（单按显示倒计时） |
| 待保存确认 | `Enter` | 确认保存录音到 `Documents\Recordings\` |

## 构建与运行

需要 Rust `>= 1.100`（`gpui 0.3.0` 依赖 `str::trim_prefix` 与 `std::mem::DropGuard`，可通过 `rustup update stable` 升级）及 MSVC + Windows SDK（含 `rc.exe`）构建环境：

```powershell
cd gui
cargo test --locked
cargo build --release --locked
```

生成的可执行文件位于 `gui/target/release/win-audio-recorder-gui.exe`。

支持的命令行参数：

```powershell
.\target\release\win-audio-recorder-gui.exe --version
.\target\release\win-audio-recorder-gui.exe --minimized
.\target\release\win-audio-recorder-gui.exe --test-reminder
.\target\release\win-audio-recorder-gui.exe --test-update
.\target\release\win-audio-recorder-gui.exe --duration 3 --format mp3
.\target\release\win-audio-recorder-gui.exe --duration 3 --format wav --no-mic --output .\test.wav
```
