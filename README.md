<div align="center">
  <img src="gui/assets/app-icon.png" width="96" alt="win-audio-recorder">
  <h1>win-audio-recorder</h1>
  <p>Windows 会议录音工具。电脑里放出的声音和你的麦克风一起录下来。</p>
  <p>不用开“立体声混音”，下载即用。</p>
</div>

## 下载

| 版本 | Intel / AMD (x64) | 骁龙 (ARM64) |
| --- | --- | --- |
| **图形界面版**（推荐） | [下载](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-x64.exe) | [下载](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-gui-win-arm64.exe) |
| 命令行版 | [下载](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-win-x64.exe) | [下载](https://github.com/saladfinger123/win-audio-recorder/releases/latest/download/win-audio-recorder-win-arm64.exe) |

历史版本和校验文件见 [Releases](https://github.com/saladfinger123/win-audio-recorder/releases)。

## 特点

- 自动使用默认扬声器和麦克风。没有麦克风时只录系统声音。
- 保存为单声道 MP3，适合转文字和写会议纪要。编码不了时改存 WAV。
- 连按两次 `Esc` 才会停止，避免误触。
- 图形界面版还能：检测到会议开始时提醒录音、后台驻留托盘、异常退出后找回录音、自动更新。详见[图形界面版说明](gui/README.md)。

文件默认存到 `文档\Recordings\`，以时间命名。

## 命令行版按键

| 按键 | 作用 |
| --- | --- |
| `Enter` | 开始录音 / 录完后打开所在文件夹 |
| `Esc` 两次（2 秒内） | 停止并保存 |
| `R` | 重新识别扬声器和麦克风 |
| `Q` | 退出 |

可选参数：`--duration <秒>`、`--output <路径>`、`--version`。

想要桌面快捷方式，把 [`install.ps1`](install.ps1) 和 exe 放在同一个文件夹，右键“使用 PowerShell 运行”。

## 从源码运行

```powershell
git clone https://github.com/saladfinger123/win-audio-recorder.git
cd win-audio-recorder
uv run --python 3.13 record_audio.py
```

图形界面版用 Rust 和 GPUI 编写，构建方法见 [`gui/README.md`](gui/README.md)。

## 常见问题

**戴 USB 耳机录音时，耳机里能听到自己的声音？**
本工具不做耳返。很多会议耳机（如 Jabra）在麦克风启用时会自己打开“侧音 (Sidetone)”，到耳机的配套软件里关掉即可。

## 许可

[MIT](LICENSE)
