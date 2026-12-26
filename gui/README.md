# win-audio-recorder GUI (Rust + GPUI)

[![Latest Release](https://img.shields.io/github/v/release/saladfinger123/win-audio-recorder?style=for-the-badge&label=VERSION&color=FF4D00)](https://github.com/saladfinger123/win-audio-recorder/releases/latest)
[![下载 GUI 版 Windows x64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_GUI_%E7%89%88-Windows_x64-FF4D00?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-x64.exe)
[![下载 GUI 版 Windows ARM64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_GUI_%E7%89%88-Windows_ARM64-18181B?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-arm64.exe)

基于 Rust 与 [GPUI](https://crates.io/crates/gpui) 实现的原生 Windows（x64 / ARM64）桌面图形界面（独立置于 `gui/` 目录，与根目录 Python CLI 共存，当前版本 `v1.4.1`）。

## 功能特性

- **工业硬件风双主题与无障碍键盘导航**：默认 **Field 拉丝铝亮色机身**，顶栏支持一键切换 **Obsidian 炭黑暗色机身**（全量关键文本与橘红/琥珀状态色均通过 WCAG AA ≥ 4.5:1 对比度测试），内置 24 枚纯内存线性 SVG 图标与嵌入式 Win32 双态多分辨率应用图标；主窗口所有交互控件均支持 `Tab` / `Shift+Tab` 顺序聚焦、可视焦点环与 UIA 辅助标签，`Enter` / `Space` 仅触发当前聚焦控件，不会误触发全局录/存快捷键。
- **凹陷式 OLED 遥测视窗、信号驱动动效与迷你控制条**：等宽数字（`tnum`）`HH:MM:SS` 单数字滚动时间码、实时文件大小、基于真实音频帧亚像素连续滚屏的 48 柱渐变余辉声波（含峰值残影与强瞬态写入头火花）、双路 24 段式 LED 电平表，以及覆盖开机自检、点火双环、录音键 48 刻度声控光环、停录琥珀扫描线、保存汇聚与回执对勾描绘、420ms 主题旋转横扫、路由/设备列表错峰入场与会议卡片边框走光的成套动效（严格遵守 Windows「减少动态效果」设置、最高 60fps 限帧且待机/隐藏零动画帧）；支持一键切换可拖动置顶迷你控制条（带底边 2px 声控光带与状态色闪过），自动记忆跨屏位置并在恢复时钳制到可见显示器，发生麦克风断开或写入异常时显示琥珀色告警指示并可一键展开主窗口。
- **录音高可靠防护与崩溃恢复**：
  - **崩溃与退出恢复**：录音期间流式写入 `%TEMP%\win-audio-recorder\pending_*`（并保留原始时间戳与会议标签）；异常强杀后下次启动自动发现未保存录音，在主窗口顶部提示数量与总大小（`--minimized` 时不抢焦点并通过托盘提示呈现），WAV 文件保存前自动修复 RIFF/data 头长度。
  - **防误删与安全退出**：≥ 30 秒录音点击「不保存」需 3 秒内二次点击确认；待保存态点击窗口关闭（`X`）在有托盘时收起托盘、无托盘时保持窗口打开；通过托盘「退出程序」或系统关机/注销退出时，录音中自动停止并保存到当前保存目录（失败则保留暂存文件），待保存态不删除也不静默自动保存，留待下次启动恢复。
  - **写入失败兜底**：中途磁盘写入异常时仍尽量刷盘封包（WAV 同步尝试修头），若已录有有效音频则进入常规保存确认并附明确警告（`--duration` 无头模式仍返回非零退出码）。
- **设备断线重连、默认跟随与持久化记忆**：
  - 支持区分「跟随系统默认」与「锁定指定设备」，并将用户显式选择的输出/输入设备持久化至 `settings.ini`（设备拔出离线时暂用默认但保留原配置）。
  - 录音中途流中断时自动尝试重连（优先原设备，随后回落系统默认，同步重置重采样器与流格式，期间混音器按时钟补静音保持时间轴连续）：输出设备在约 10 秒内持续重试，超时才停止录音；麦克风在 10 秒后降级为仅录系统声音、持续提示告警并按低频后台重试恢复。
  - 「跟随系统默认」模式下录音期间约每秒检测 Windows 默认设备变更并自动无缝切换。
- **可配置保存目录**：默认保存至 `Documents\Recordings\`（兼容 OneDrive 重定向），可在「音频路由与输出」的保存目录行点击「更改」通过原生 Windows 文件夹选择器切换目录或一键恢复默认（配置持久化至 `settings.ini`，支持中文/空格/`=` 路径）；选择时实测可写，保存时若自定义目录不可用则保留暂存文件并提示重试或改存默认目录，绝不静默切换。
- **后台常驻与系统托盘**：
  - 点击主窗口关闭（`X`）、最小化（`_`）或顶栏「托盘」按钮，窗口收起到系统托盘后台驻留，不中断正在进行的录音或会议监听。
  - 托盘图标在录制中自动切换为信号橘红小红点态并实时更新悬停计时；左键点击托盘或再次双击 `.exe`（单实例保护）可直接唤醒主窗口；右键菜单支持开始/停止录音、会议自动提醒开关、开机自启开关（默认关闭，静默启动到托盘）与安全退出。
- **会议开始自动提醒与一键录制**：
  - 后台低开销监听 WASAPI 活跃音频会话，支持 Zoom、Microsoft Teams、腾讯会议 / VooV、飞书、钉钉、企业微信、Webex、Slack、Discord 及 Chrome / Edge / Firefox 网页会议（含防抖与同场会议冷却，避免大厅挂机误报）。
  - 检测到会议开始时，在右下角弹出置顶但不抢占焦点的 TE 风格卡片；点击「一键开始录制」短暂提示「已开始后台录制」后自动收起，静默在后台开始录音并点亮托盘红点，落盘文件名自动附加会议来源标签（如 `YYYYMMDD_HHMM_腾讯会议.mp3`）。
- **自动更新提醒与一键原地更新**：
  - 启动延迟静默检查 + 后台每 24 小时检查 GitHub Releases（按架构自动匹配 `x64` / `arm64`，匿名 API 限流时自动降级为网页重定向检测）；录音中或待保存确认态自动隐藏顶部新版本横幅避免中断（底栏仍保留更新入口）。
  - 点击「一键更新」通过原生 `WinHTTP`（自动继承系统代理）流式下载、强制校验 `SHA256SUMS.txt` 与 PE 文件头后原地安全交换重启，并保留快捷方式与开机自启路径。

## 快捷键

| 阶段 | 按键 | 作用 |
| --- | --- | --- |
| 任意 | `Tab` / `Shift+Tab` | 在主窗口交互控件间切换焦点（焦点在控件上时 `Enter` / `Space` 仅激活该控件） |
| 待机（焦点在主窗口） | `Enter` | 开始录音 |
| 待机 / 待保存 | `R` | 刷新系统音频设备列表 |
| 录音中 | 2 秒内连按两次 `Esc` | 停止录音进入保存确认（单按显示倒计时） |
| 待保存确认（焦点在主窗口） | `Enter` | 确认保存录音到当前保存目录 |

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
