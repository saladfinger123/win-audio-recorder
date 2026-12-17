# /// script
# requires-python = ">=3.11,<3.14"
# dependencies = [
#   "soundcard>=0.4.6",
#   "soundfile>=0.13",
#   "numpy>=2.0",
# ]
# ///
"""Windows WASAPI Loopback + 默认麦克风混录脚本（面向会议纪要与转录）。"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from dataclasses import dataclass
from datetime import datetime
import io
import math
import msvcrt
import os
from pathlib import Path
import queue
import subprocess
import sys
import threading
import time
import uuid
import warnings

import numpy as np
import soundcard as sc
import soundfile as sf

__version__ = "1.2.1"

CAPTURE_RATE = 48000
BLOCK_FRAMES = 4800  # 100 ms；同时为 3 的整数倍，便于 48k -> 16k 降采样
APP_TITLE = "录制电脑音频"
_FOLDERID_DOCUMENTS = uuid.UUID("{FDD39AD0-238F-46AF-ADB4-6C85480369C7}")

STD_INPUT_HANDLE = -10
ENABLE_PROCESSED_INPUT = 0x0001
CTRL_C_EVENT = 0
CTRL_BREAK_EVENT = 1
CTRL_CLOSE_EVENT = 2
CTRL_LOGOFF_EVENT = 5
CTRL_SHUTDOWN_EVENT = 6
CF_UNICODETEXT = 13
GMEM_MOVEABLE = 0x0002

_HANDLER_ROUTINE = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.DWORD)


@dataclass(frozen=True)
class OutputFormat:
    ext: str
    out_rate: int
    sf_format: str
    sf_subtype: str
    label: str


class DoubleEscDetector:
    """2 秒内连按两次 Esc 触发停止。"""

    def __init__(self, window: float = 2.0) -> None:
        self.window = window
        self.first_esc_time: float | None = None

    def is_armed(self, now: float) -> bool:
        if self.first_esc_time is None:
            return False
        if now - self.first_esc_time > self.window:
            self.first_esc_time = None
            return False
        return True

    def feed(self, ch: bytes, now: float) -> bool:
        if ch != b"\x1b":
            self.is_armed(now)
            return False
        if self.is_armed(now):
            self.first_esc_time = None
            return True
        self.first_esc_time = now
        return False


def _configure_stdio() -> None:
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            try:
                stream.reconfigure(encoding="utf-8", errors="replace")
            except Exception:
                pass


def _setup_win32_apis():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    ole32 = ctypes.WinDLL("ole32", use_last_error=False)
    shell32 = ctypes.WinDLL("shell32", use_last_error=False)

    kernel32.GetStdHandle.argtypes = [wintypes.DWORD]
    kernel32.GetStdHandle.restype = wintypes.HANDLE

    kernel32.GetConsoleMode.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    kernel32.GetConsoleMode.restype = wintypes.BOOL

    kernel32.SetConsoleMode.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel32.SetConsoleMode.restype = wintypes.BOOL

    kernel32.SetConsoleTitleW.argtypes = [wintypes.LPCWSTR]
    kernel32.SetConsoleTitleW.restype = wintypes.BOOL

    kernel32.SetConsoleCtrlHandler.argtypes = [_HANDLER_ROUTINE, wintypes.BOOL]
    kernel32.SetConsoleCtrlHandler.restype = wintypes.BOOL

    kernel32.GlobalAlloc.argtypes = [wintypes.UINT, ctypes.c_size_t]
    kernel32.GlobalAlloc.restype = wintypes.HGLOBAL

    kernel32.GlobalLock.argtypes = [wintypes.HGLOBAL]
    kernel32.GlobalLock.restype = ctypes.c_void_p

    kernel32.GlobalUnlock.argtypes = [wintypes.HGLOBAL]
    kernel32.GlobalUnlock.restype = wintypes.BOOL

    kernel32.GlobalFree.argtypes = [wintypes.HGLOBAL]
    kernel32.GlobalFree.restype = wintypes.HGLOBAL

    user32.OpenClipboard.argtypes = [wintypes.HWND]
    user32.OpenClipboard.restype = wintypes.BOOL

    user32.EmptyClipboard.argtypes = []
    user32.EmptyClipboard.restype = wintypes.BOOL

    user32.SetClipboardData.argtypes = [wintypes.UINT, wintypes.HANDLE]
    user32.SetClipboardData.restype = wintypes.HANDLE

    user32.CloseClipboard.argtypes = []
    user32.CloseClipboard.restype = wintypes.BOOL

    ole32.CoInitializeEx.argtypes = [ctypes.c_void_p, wintypes.DWORD]
    ole32.CoInitializeEx.restype = ctypes.c_long

    ole32.CoUninitialize.argtypes = []
    ole32.CoUninitialize.restype = None

    ole32.CoTaskMemFree.argtypes = [ctypes.c_void_p]
    ole32.CoTaskMemFree.restype = None

    shell32.SHGetKnownFolderPath.argtypes = [
        ctypes.c_void_p,
        wintypes.DWORD,
        wintypes.HANDLE,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    shell32.SHGetKnownFolderPath.restype = ctypes.c_long

    return kernel32, user32, ole32, shell32


_KERNEL32, _USER32, _OLE32, _SHELL32 = _setup_win32_apis()


def get_documents_dir() -> Path:
    """获取当前用户文档目录（兼容 OneDrive 重定向），失败时回退到 ~/Documents。"""
    guid_buf = ctypes.create_string_buffer(_FOLDERID_DOCUMENTS.bytes_le, 16)
    p_path = ctypes.c_void_p()
    try:
        hr = _SHELL32.SHGetKnownFolderPath(guid_buf, 0, None, ctypes.byref(p_path))
        if hr == 0 and p_path.value:
            return Path(ctypes.wstring_at(p_path.value))
    except Exception:
        pass
    finally:
        if p_path.value:
            _OLE32.CoTaskMemFree(p_path)
    return Path.home() / "Documents"


def get_recordings_dir() -> Path:
    return get_documents_dir() / "Recordings"


def set_console_title(title: str) -> None:
    try:
        _KERNEL32.SetConsoleTitleW(title)
    except Exception:
        pass


@contextmanager
def disable_ctrl_c_input():
    """录音期间临时关闭 ENABLE_PROCESSED_INPUT，忽略 Ctrl+C 并于退出时恢复。"""
    handle = _KERNEL32.GetStdHandle(wintypes.DWORD(STD_INPUT_HANDLE))
    mode = wintypes.DWORD()
    if not handle or handle == wintypes.HANDLE(-1).value or not _KERNEL32.GetConsoleMode(handle, ctypes.byref(mode)):
        yield
        return

    old_mode = mode.value
    _KERNEL32.SetConsoleMode(handle, old_mode & ~ENABLE_PROCESSED_INPUT)
    try:
        yield
    finally:
        _KERNEL32.SetConsoleMode(handle, old_mode)


def copy_to_clipboard(text: str) -> bool:
    opened = False
    for attempt in range(3):
        if _USER32.OpenClipboard(None):
            opened = True
            break
        if attempt < 2:
            time.sleep(0.025)
    if not opened:
        return False
    hmem = None
    try:
        _USER32.EmptyClipboard()
        raw = (text + "\0").encode("utf-16-le")
        hmem = _KERNEL32.GlobalAlloc(GMEM_MOVEABLE, len(raw))
        if not hmem:
            return False
        ptr = _KERNEL32.GlobalLock(hmem)
        if not ptr:
            _KERNEL32.GlobalFree(hmem)
            return False
        try:
            ctypes.memmove(ptr, raw, len(raw))
        finally:
            _KERNEL32.GlobalUnlock(hmem)
        if not _USER32.SetClipboardData(CF_UNICODETEXT, hmem):
            _KERNEL32.GlobalFree(hmem)
            return False
        hmem = None  # 剪贴板已接管内存所有权
        return True
    except Exception:
        if hmem:
            _KERNEL32.GlobalFree(hmem)
        return False
    finally:
        _USER32.CloseClipboard()


def open_and_select_file(path: Path) -> None:
    subprocess.Popen(f'explorer.exe /select,"{path}"')


def _wav_output_format() -> OutputFormat:
    return OutputFormat(
        ext=".wav",
        out_rate=16000,
        sf_format="WAV",
        sf_subtype="PCM_16",
        label="WAV 16-bit PCM 单声道 16000 Hz",
    )


def detect_output_format() -> OutputFormat:
    """优先使用 soundfile 原生单声道 MP3，不支持时降级为 16kHz 16-bit PCM WAV。"""
    try:
        if sf.check_format("MP3", "MPEG_LAYER_III"):
            buf = io.BytesIO()
            with sf.SoundFile(
                buf,
                mode="w",
                samplerate=CAPTURE_RATE,
                channels=1,
                format="MP3",
                subtype="MPEG_LAYER_III",
            ) as f:
                f.write(np.zeros(CAPTURE_RATE // 10, dtype=np.float32))
            if len(buf.getvalue()) > 0:
                return OutputFormat(
                    ext=".mp3",
                    out_rate=CAPTURE_RATE,
                    sf_format="MP3",
                    sf_subtype="MPEG_LAYER_III",
                    label="MP3 单声道 48000 Hz",
                )
    except Exception:
        pass
    return _wav_output_format()


def resolve_output_format(default_fmt: OutputFormat, output_override: Path | None) -> OutputFormat:
    """若用户通过 --output 指定 .wav 后缀，自动使用 WAV 16kHz，避免把 MP3 数据写入 .wav。"""
    if output_override is not None and output_override.suffix.lower() == ".wav":
        return _wav_output_format()
    return default_fmt


def to_mono(chunk: np.ndarray) -> np.ndarray:
    if chunk.ndim == 2 and chunk.shape[1] > 1:
        return chunk.mean(axis=1, dtype=np.float32)
    return chunk.reshape(-1).astype(np.float32, copy=False)


def downsample_48k_to_16k(mono: np.ndarray) -> np.ndarray:
    n = (len(mono) // 3) * 3
    if n == 0:
        return np.zeros(0, dtype=np.float32)
    return mono[:n].reshape(-1, 3).mean(axis=1, dtype=np.float32)


def _patch_soundcard_propvariant() -> None:
    """soundcard 0.4.6 的 PROPVARIANT 定义仅 16 字节，64 位 Windows（x64/ARM64）需 24 字节且先清零。"""
    if ctypes.sizeof(ctypes.c_void_p) != 8:
        return

    import soundcard.mediafoundation as mf

    if getattr(mf._PropVariant, "_patched_win64", False):
        return

    class _SafePropVariant:
        _patched_win64 = True

        def __init__(self) -> None:
            raw = mf._ole32.CoTaskMemAlloc(24)
            if raw == mf._ffi.NULL:
                raise MemoryError("CoTaskMemAlloc(24) failed")
            ctypes.memset(int(mf._ffi.cast("uintptr_t", raw)), 0, 24)
            self.ptr = mf._ffi.cast("PROPVARIANT *", raw)

        def __del__(self) -> None:
            ptr = getattr(self, "ptr", None)
            if ptr is None or ptr == mf._ffi.NULL:
                return
            self.ptr = mf._ffi.NULL
            try:
                mf._ole32.PropVariantClear(ptr)
                mf._ole32.CoTaskMemFree(ptr)
            except Exception:
                pass

    mf._PropVariant = _SafePropVariant


def detect_devices():
    _patch_soundcard_propvariant()
    warnings.filterwarnings("ignore", category=sc.SoundcardRuntimeWarning)
    speaker = sc.default_speaker()
    try:
        loopback = sc.get_microphone(speaker.id, include_loopback=True)
    except Exception:
        loopback = sc.get_microphone(speaker.name, include_loopback=True)
    try:
        mic = sc.default_microphone()
    except Exception:
        mic = None
    return speaker, loopback, mic


def print_device_lines(speaker, mic) -> None:
    print(f"系统声音（Output / Loopback）：{speaker.name}（{speaker.channels} 声道）")
    if mic is not None:
        print(f"录音设备（Input / 麦克风）   ：{mic.name}（{mic.channels} 声道）")
    else:
        print("录音设备（Input / 麦克风）   ：未检测到可用麦克风（将仅录制系统声音）")


def _read_single_key() -> bytes:
    ch = msvcrt.getch()
    if ch in (b"\x00", b"\xe0") and msvcrt.kbhit():
        msvcrt.getch()
        return b""
    return ch


def _poll_esc(detector: DoubleEscDetector, now: float) -> bool:
    triggered = False
    while msvcrt.kbhit():
        ch = msvcrt.getch()
        if ch in (b"\x00", b"\xe0"):
            if msvcrt.kbhit():
                msvcrt.getch()
            continue
        if ch == b"\x03":
            continue
        if detector.feed(ch, now):
            triggered = True
    return triggered


def _capture_worker(
    device,
    out_queue: queue.Queue[np.ndarray | None],
    stop_event: threading.Event,
    errors: list[str],
    label: str,
) -> None:
    hr = _OLE32.CoInitializeEx(None, 0)  # COINIT_MULTITHREADED
    com_inited = hr in (0, 1)
    try:
        # 使用设备原生声道数，避免 soundcard 不改写 dwChannelMask 触发不支持格式错误
        with device.recorder(samplerate=CAPTURE_RATE, channels=None, blocksize=BLOCK_FRAMES) as rec:
            while not stop_event.is_set():
                data = rec.record(numframes=BLOCK_FRAMES)
                mono = to_mono(data)
                if out_queue.full():
                    try:
                        out_queue.get_nowait()
                    except queue.Empty:
                        pass
                try:
                    out_queue.put_nowait(mono)
                except queue.Full:
                    pass
    except Exception as exc:
        errors.append(f"{label}采集异常：{exc}")
    finally:
        while True:
            try:
                out_queue.put_nowait(None)
                break
            except queue.Full:
                try:
                    out_queue.get_nowait()
                except queue.Empty:
                    break
        if com_inited:
            _OLE32.CoUninitialize()


def _pop_latest_mic_chunk(
    q_mic: queue.Queue[np.ndarray | None],
    timeout: float = 0.05,
    max_backlog: int = 2,
) -> tuple[np.ndarray | None, bool]:
    """从麦克风队列取块；积压超过阈值时丢弃过旧块，防止麦克风相对系统声永久滞后。"""
    try:
        chunk = q_mic.get(timeout=timeout)
    except queue.Empty:
        return None, False

    if chunk is None:
        return None, True

    while q_mic.qsize() > max_backlog:
        try:
            newer = q_mic.get_nowait()
        except queue.Empty:
            break
        if newer is None:
            return None, True
        chunk = newer
    return chunk, True


def _next_output_path(ext: str, output_override: Path | None) -> Path:
    if output_override is not None:
        output_override.parent.mkdir(parents=True, exist_ok=True)
        return output_override
    recordings_dir = get_recordings_dir()
    recordings_dir.mkdir(parents=True, exist_ok=True)
    stem = datetime.now().strftime("%Y%m%d_%H%M%S")
    candidate = recordings_dir / f"{stem}{ext}"
    idx = 1
    while candidate.exists():
        candidate = recordings_dir / f"{stem}_{idx}{ext}"
        idx += 1
    return candidate


def _format_hms(seconds: float) -> str:
    sec = max(0, int(seconds))
    h, rem = divmod(sec, 3600)
    m, s = divmod(rem, 60)
    return f"{h:02d}:{m:02d}:{s:02d}"


def _format_size(num_bytes: int) -> str:
    if num_bytes < 1024:
        return f"{num_bytes} B"
    if num_bytes < 1024 * 1024:
        return f"{num_bytes / 1024:.1f} KB"
    return f"{num_bytes / (1024 * 1024):.2f} MB"


def _clear_console() -> None:
    if sys.stdout.isatty():
        os.system("cls")


def record_session(
    speaker,
    loopback,
    mic,
    fmt: OutputFormat,
    duration: float | None = None,
    output_override: Path | None = None,
) -> tuple[Path, float]:
    out_path = _next_output_path(fmt.ext, output_override)
    _clear_console()
    print("=" * 64)
    print(f" {APP_TITLE} v{__version__}")
    print("=" * 64)
    print_device_lines(speaker, mic)
    print(f"输出文件：{out_path}")
    print("-" * 64)

    q_sys: queue.Queue[np.ndarray | None] = queue.Queue(maxsize=20)
    q_mic: queue.Queue[np.ndarray | None] = queue.Queue(maxsize=20)
    stop_event = threading.Event()
    file_closed_event = threading.Event()
    errors: list[str] = []

    @_HANDLER_ROUTINE
    def ctrl_handler(ctrl_type: int) -> bool:
        if ctrl_type == CTRL_C_EVENT:
            return True
        if ctrl_type in (CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT):
            stop_event.set()
            file_closed_event.wait(timeout=3.5)
            return ctrl_type == CTRL_BREAK_EVENT
        return False

    t_sys = threading.Thread(
        target=_capture_worker,
        args=(loopback, q_sys, stop_event, errors, "系统声音"),
        daemon=True,
    )
    t_mic = (
        threading.Thread(
            target=_capture_worker,
            args=(mic, q_mic, stop_event, errors, "麦克风"),
            daemon=True,
        )
        if mic is not None
        else None
    )

    frames_written = 0
    detector = DoubleEscDetector(window=2.0)
    mic_active = t_mic is not None
    last_title_sec = -1
    interactive = duration is None

    _KERNEL32.SetConsoleCtrlHandler(ctrl_handler, True)
    try:
        with disable_ctrl_c_input():
            t_sys.start()
            if t_mic is not None:
                t_mic.start()

            start_time = time.monotonic()
            with sf.SoundFile(
                out_path,
                mode="w",
                samplerate=fmt.out_rate,
                channels=1,
                format=fmt.sf_format,
                subtype=fmt.sf_subtype,
            ) as writer:
                while True:
                    now = time.monotonic()
                    if interactive and _poll_esc(detector, now):
                        stop_event.set()
                    if duration is not None and (now - start_time) >= duration:
                        stop_event.set()

                    elapsed = now - start_time
                    hms = _format_hms(elapsed)
                    if int(elapsed) != last_title_sec:
                        last_title_sec = int(elapsed)
                        set_console_title(f"[录音中 {hms}] {APP_TITLE}")

                    if detector.is_armed(now):
                        status = f"\r录音中 {hms} | 再按一次 Esc 停止录音          "
                    else:
                        status = f"\r录音中 {hms} | 连按两次 Esc 停止并保存      "
                    sys.stdout.write(status)
                    sys.stdout.flush()

                    if stop_event.is_set() and q_sys.empty():
                        break

                    try:
                        sys_chunk = q_sys.get(timeout=0.15)
                    except queue.Empty:
                        continue

                    if sys_chunk is None:
                        stop_event.set()
                        break

                    if mic_active:
                        mic_chunk, got_mic = _pop_latest_mic_chunk(q_mic, timeout=0.05)
                        if not got_mic:
                            mic_chunk = np.zeros(len(sys_chunk), dtype=np.float32)
                        elif mic_chunk is None:
                            mic_active = False
                            errors.append("麦克风流提前结束，后续片段仅保留系统声音。")
                            mic_chunk = np.zeros(len(sys_chunk), dtype=np.float32)

                        if len(mic_chunk) != len(sys_chunk):
                            if len(mic_chunk) < len(sys_chunk):
                                mic_chunk = np.pad(mic_chunk, (0, len(sys_chunk) - len(mic_chunk)))
                            else:
                                mic_chunk = mic_chunk[: len(sys_chunk)]
                        mixed = np.clip(sys_chunk + mic_chunk, -1.0, 1.0)
                    else:
                        mixed = sys_chunk

                    if fmt.out_rate == 16000:
                        mixed = downsample_48k_to_16k(mixed)
                    if len(mixed) > 0:
                        writer.write(mixed)
                        frames_written += len(mixed)
    finally:
        stop_event.set()
        file_closed_event.set()
        t_sys.join(timeout=2.0)
        if t_mic is not None:
            t_mic.join(timeout=2.0)
        _KERNEL32.SetConsoleCtrlHandler(ctrl_handler, False)
        set_console_title(APP_TITLE)

    print()  # 换行结束单行状态刷新
    if frames_written == 0 and errors:
        try:
            out_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise RuntimeError("；".join(errors))
    for err in errors:
        print(f"[提示] {err}")

    actual_duration = frames_written / fmt.out_rate if fmt.out_rate else 0.0
    return out_path, actual_duration


def main() -> int:
    _configure_stdio()

    parser = argparse.ArgumentParser(description="WASAPI Loopback + 麦克风混录工具")
    parser.add_argument("--version", action="store_true", help="输出版本并退出")
    parser.add_argument("--duration", type=float, default=None, help="自动录制指定秒数后停止（测试用）")
    parser.add_argument("--output", type=Path, default=None, help="自定义输出路径（测试用）")
    args = parser.parse_args()

    if args.version:
        print(f"win-audio-recorder {__version__}")
        return 0

    if args.duration is not None and (not math.isfinite(args.duration) or args.duration <= 0):
        parser.error("--duration 必须大于 0")

    set_console_title(APP_TITLE)
    fmt = resolve_output_format(detect_output_format(), args.output)

    if args.duration is not None:
        speaker, loopback, mic = detect_devices()
        out_path, actual_duration = record_session(
            speaker, loopback, mic, fmt, duration=args.duration, output_override=args.output
        )
        size = out_path.stat().st_size if out_path.exists() else 0
        print(f"已保存：{out_path}")
        print(f"时长：{_format_hms(actual_duration)}（{actual_duration:.2f} 秒） | 大小：{_format_size(size)}")
        return 0

    while True:
        _clear_console()
        print("=" * 64)
        print(f" {APP_TITLE} v{__version__}（WASAPI Loopback + 麦克风混录）")
        print("=" * 64)
        speaker, loopback, mic = detect_devices()
        print_device_lines(speaker, mic)
        print(f"输出格式                    ：{fmt.label}")
        print(f"保存目录                    ：{get_recordings_dir()}")
        print("-" * 64)
        print("Enter 开始录音 / R 刷新设备 / Q 退出")

        while True:
            key = _read_single_key()
            if key in (b"\r", b"\n"):
                break
            if key in (b"r", b"R"):
                speaker = None
                break
            if key in (b"q", b"Q"):
                return 0
        if speaker is None:
            continue

        out_path, actual_duration = record_session(speaker, loopback, mic, fmt)
        size = out_path.stat().st_size if out_path.exists() else 0
        copied = copy_to_clipboard(str(out_path))
        print("-" * 64)
        print(f"已保存：{out_path}")
        print(f"时长：{_format_hms(actual_duration)}（{actual_duration:.2f} 秒） | 大小：{_format_size(size)}")
        print("路径已复制到剪贴板。" if copied else "未能写入剪贴板，请手动复制上方路径。")
        print("按 Enter 打开目录并选中该文件 / 按 Q 退出")
        while True:
            key = _read_single_key()
            if key in (b"\r", b"\n"):
                open_and_select_file(out_path)
                return 0
            if key in (b"q", b"Q", b"\x1b"):
                return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"\n[错误] 录音程序异常退出：{exc}", file=sys.stderr)
        if sys.stdin.isatty():
            print("按任意键关闭窗口...")
            _read_single_key()
        sys.exit(1)
