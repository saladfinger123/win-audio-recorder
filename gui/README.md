# win-audio-recorder GUI (Rust + GPUI)

基于 Rust 与 [GPUI](https://crates.io/crates/gpui) 实现的原生 Windows（x64 / ARM64）桌面图形界面（独立置于 `gui/` 目录，与根目录 Python CLI 共存）。

## 功能特性

- **工业硬件风双主题**：默认 **Field 拉丝铝亮色机身**，顶栏支持一键切换 **Obsidian 炭黑暗色机身**，内置纯内存线性 SVG 图标与嵌入式 Win32 多分辨率应用图标。
- **凹陷式 OLED 遥测视窗**：等宽数字（`tnum`）`HH:MM:SS` 主时间码、实时文件大小、48 柱镜像对称声波以及 `SYS` / `MIC` 双路 24 段式 LED 电平表。
- **原生 WASAPI 双路混录**：同步采集任意活跃扬声器（WASAPI Loopback）与麦克风输入并实时混音；支持硬件拨动式麦克风开关与快捷刷新热插拔设备。
- **内置双格式编码**：
  - `MP3 · 48K`：内置 LAME 编码器流式输出 `48000 Hz` 单声道 `.mp3`。
  - `WAV · 16K`：48kHz 采集后 3:1 降采样写入 `16000 Hz` 16-bit PCM 单声道 `.wav`。
- **窗口高度自适应**：根据当前展开的设备列表、确认面板或保存结果卡片自动调整窗口高度（受屏幕可见工作区约束，不干扰用户手动拖拽或最大化）。
- **防误触与停录确认保存**：
  - 录音期间流式写入系统临时目录；`2` 秒内连按两次 `Esc` 才触发停止。
  - 停止后由用户明确选择「保存录音 (`Enter`)」或「不保存」（`Esc` 不会误触发丢弃）；确认保存后安全移入 `Documents\Recordings\`，自动复制路径到剪贴板并支持一键定位文件。
  - 录音进行中直接关闭窗口时会自动刷盘并落盘保存，避免意外丢数据。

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

支持的命令行测试参数：

```powershell
.\target\release\win-audio-recorder-gui.exe --version
.\target\release\win-audio-recorder-gui.exe --duration 3 --format mp3
.\target\release\win-audio-recorder-gui.exe --duration 3 --format wav --no-mic --output .\test.wav
```
