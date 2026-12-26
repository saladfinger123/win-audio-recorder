# win-audio-recorder

[![Latest Release](https://img.shields.io/github/v/release/saladfinger123/win-audio-recorder?style=for-the-badge&label=VERSION&color=FF4D00)](https://github.com/saladfinger123/win-audio-recorder/releases/latest)
[![Windows x64 & ARM64](https://img.shields.io/badge/Windows-x64%20%7C%20ARM64-18181B?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-4A4A50?style=for-the-badge)](LICENSE)

Windows **x64** 与 **ARM64** 通用会议录音工具（提供 **Rust + GPUI 原生图形界面版** 与 **Python 命令行版**）：基于 WASAPI Loopback 同步录制系统播放音频与默认麦克风输入，并混音保存为适合语音转录与会议纪要的音频文件（无需手动开启「立体声混音」）。

> Lightweight Windows x64 & ARM64 WASAPI loopback + microphone meeting audio recorder (native Rust + GPUI desktop app & Python CLI) outputting transcription-ready MP3/WAV files.

### 立即下载（当前版本 `v1.4.1`）

[![下载 GUI 版 Windows x64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_GUI_%E7%89%88-Windows_x64_(%E6%8E%A8%E8%8D%90)-FF4D00?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-x64.exe)
[![下载 GUI 版 Windows ARM64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_GUI_%E7%89%88-Windows_ARM64-FF4D00?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-arm64.exe)
[![下载 CLI 版 Windows x64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_CLI_%E7%89%88-Windows_x64-18181B?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-win-x64.exe)
[![下载 CLI 版 Windows ARM64](https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD_CLI_%E7%89%88-Windows_ARM64-18181B?style=for-the-badge)](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-win-arm64.exe)

> 查看全部历史版本与更新日志：[GitHub Releases](https://github.com/saladfinger123/win-audio-recorder/releases) ｜ 校验文件：[SHA256SUMS.txt](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/SHA256SUMS.txt)

## 核心特性

- **双架构免编译支持**：同时适配 **Windows x64** 与 **Windows ARM64**，提供 Releases 单文件 `.exe` 与 `uv` 源码直跑两种方式，无需本地 Visual Studio / C++ 编译环境。
- **双路同步混录**：自动识别默认输出设备（WASAPI Loopback）与默认麦克风，按各设备原生声道采集后在内存混音写入，无可用麦克风时自动降级为仅录系统声音。
- **转录友好格式**：默认流式写入 `48000 Hz` 单声道 `.mp3`；若所在环境不支持 MP3 编码，自动降级为 48kHz 采集后降采样写入 `16000 Hz` 16-bit PCM 单声道 `.wav`。
- **防误触停止与安全封包**：
  - 录音期间临时屏蔽控制台 `Ctrl+C`，避免复制操作误中断录音。
  - **2 秒内连按两次 `Esc`** 停止录音并正常封装文件；同时捕获窗口关闭事件尽量完成刷盘与文件头写入。
- **快捷交互**：待机界面支持 `R` 刷新热插拔音频设备；录制完成后自动复制文件路径到剪贴板，支持一键打开资源管理器并选中该文件。

## 快速使用

### 方式一：直接下载可执行文件（推荐）

最新正式版（`v1.4.1`）提供免安装单文件 `.exe`，按系统架构直接点击下载：

| 版本 | 适用平台 | 直接下载 |
| --- | --- | --- |
| **图形界面版（Rust + GPUI，推荐）** | Intel / AMD Windows（x64） | [win-audio-recorder-gui-win-x64.exe](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-x64.exe) |
| **图形界面版（Rust + GPUI，推荐）** | Snapdragon / Windows on ARM（ARM64） | [win-audio-recorder-gui-win-arm64.exe](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-arm64.exe) |
| **命令行版（Python CLI）** | Intel / AMD Windows（x64） | [win-audio-recorder-win-x64.exe](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-win-x64.exe) |
| **命令行版（Python CLI）** | Snapdragon / Windows on ARM（ARM64） | [win-audio-recorder-win-arm64.exe](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-win-arm64.exe) |

- 图形界面版详情见 [`gui/README.md`](gui/README.md)（支持 Field 亮色 / Obsidian 暗色双主题、OLED 声波与 24 段峰值保持 LED 电平表、后台托盘常驻、崩溃/退出未保存录音恢复、设备断线重连与默认设备跟随、可配置保存目录、会议开始自动提醒一键录制、键盘 Tab 导航与停录保存确认）。
- 双击运行即可开始使用；如需命令行版桌面快捷方式，可将 `.exe` 与 [`install.ps1`](install.ps1) 放在同一目录后右键「使用 PowerShell 运行」。

### 方式二：通过 `uv` 从源码运行

适合开发者或习惯免打包直接运行脚本的场景：

```powershell
git clone https://github.com/saladfinger123/win-audio-recorder.git
cd win-audio-recorder

# 首次运行自动安装预编译依赖（soundcard / soundfile / numpy）并启动
uv run --python 3.13 record_audio.py
```

创建桌面快捷方式「录制电脑音频」：

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

## 操作说明

| 阶段 | 按键 / 参数 | 作用 |
| --- | --- | --- |
| 待机界面 | `Enter` | 开始录音 |
| 待机界面 | `R` | 重新识别当前默认扬声器与麦克风 |
| 待机界面 | `Q` | 退出程序 |
| 录音中 | 2 秒内连按两次 `Esc` | 停止录音并保存文件（单按一次会提示倒计时，超时取消） |
| 录音结束 | `Enter` | 打开资源管理器并选中刚保存的音频文件 |
| 录音结束 | `Q` / `Esc` | 退出程序 |

默认保存目录为当前用户的 `Documents\Recordings\`（支持 OneDrive 重定向文档目录），文件名为 `YYYYMMDD_HHMMSS.mp3`。

命令行可选参数：

- `--duration <秒>`：自动录制指定秒数后退出（用于自动化测试）
- `--output <路径>`：指定输出文件路径
- `--version`：打印版本号并退出

## 常见问题

- **为什么插上 USB 耳机录音时，耳机里能听到轻微底噪或自己的声音？**
  本工具只开启音频采集流，没有软件耳返。部分会议耳机（例如 Jabra 系列）固件默认开启 **Sidetone（硬件侧音）**，一旦任意软件激活麦克风就会在耳机硬件内部把环境拾音混入听筒；可在耳机配套软件（如 Jabra Direct）中关闭 Sidetone。

## 开源协议

[MIT License](LICENSE)
