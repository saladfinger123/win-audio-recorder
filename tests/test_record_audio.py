from pathlib import Path
import queue
import sys
import unittest

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import record_audio as ra


class RecordAudioTests(unittest.TestCase):
    def test_double_esc_detector(self) -> None:
        det = ra.DoubleEscDetector(window=2.0)
        self.assertFalse(det.feed(b"\x1b", 10.0))
        self.assertTrue(det.is_armed(11.5))
        self.assertTrue(det.feed(b"\x1b", 11.5))
        self.assertFalse(det.is_armed(11.6))

        # 超过 2 秒后应重新进入首次提示态，不直接停止
        self.assertFalse(det.feed(b"\x1b", 20.0))
        self.assertFalse(det.is_armed(22.1))
        self.assertFalse(det.feed(b"\x1b", 22.1))
        self.assertTrue(det.is_armed(22.2))
        self.assertTrue(det.feed(b"\x1b", 23.0))

    def test_to_mono(self) -> None:
        c1 = np.array([[0.25], [-0.5]], dtype=np.float32)
        m1 = ra.to_mono(c1)
        self.assertEqual(m1.shape, (2,))
        self.assertTrue(np.allclose(m1, [0.25, -0.5]))

        c2 = np.array([[1.0, 0.0], [0.5, 0.5]], dtype=np.float32)
        m2 = ra.to_mono(c2)
        self.assertEqual(m2.shape, (2,))
        self.assertTrue(np.allclose(m2, [0.5, 0.5]))

        c6 = np.ones((4, 6), dtype=np.float32)
        m6 = ra.to_mono(c6)
        self.assertEqual(m6.shape, (4,))
        self.assertTrue(np.allclose(m6, 1.0))

    def test_downsample_48k_to_16k(self) -> None:
        self.assertEqual(len(ra.downsample_48k_to_16k(np.zeros(0, dtype=np.float32))), 0)
        ds = ra.downsample_48k_to_16k(np.ones(4802, dtype=np.float32))
        self.assertEqual(ds.shape, (1600,))
        self.assertTrue(np.allclose(ds, 1.0))

    def test_detect_output_format_mp3(self) -> None:
        fmt = ra.detect_output_format()
        self.assertEqual(fmt.ext, ".mp3")
        self.assertEqual(fmt.out_rate, 48000)

    def test_get_recordings_dir(self) -> None:
        rec_dir = ra.get_recordings_dir()
        self.assertIsInstance(rec_dir, Path)
        self.assertEqual(rec_dir.name, "Recordings")

    def test_resolve_output_format_respects_wav_extension(self) -> None:
        mp3_fmt = ra.detect_output_format()
        wav_fmt = ra.resolve_output_format(mp3_fmt, Path("meeting.wav"))
        self.assertEqual(wav_fmt.ext, ".wav")
        self.assertEqual(wav_fmt.out_rate, 16000)
        self.assertEqual(ra.resolve_output_format(mp3_fmt, Path("meeting.mp3")), mp3_fmt)
        self.assertEqual(ra.resolve_output_format(mp3_fmt, None), mp3_fmt)

    def test_pop_latest_mic_chunk_trims_backlog_and_keeps_sentinel(self) -> None:
        q: queue.Queue[np.ndarray | None] = queue.Queue()
        for i in range(6):
            q.put(np.full(4, float(i), dtype=np.float32))
        chunk, got = ra._pop_latest_mic_chunk(q, timeout=0.01, max_backlog=2)
        self.assertTrue(got)
        self.assertIsNotNone(chunk)
        self.assertLessEqual(q.qsize(), 2)
        self.assertGreaterEqual(float(chunk[0]), 3.0)

        # 队列含结束哨兵 None 时不应丢弃哨兵，后续读取应收到结束信号
        q2: queue.Queue[np.ndarray | None] = queue.Queue()
        for i in range(4):
            q2.put(np.full(4, float(i), dtype=np.float32))
        q2.put(None)
        last_audio, got_audio = ra._pop_latest_mic_chunk(q2, timeout=0.01, max_backlog=1)
        self.assertTrue(got_audio)
        self.assertIsNotNone(last_audio)
        end_chunk, end_got = ra._pop_latest_mic_chunk(q2, timeout=0.01, max_backlog=1)
        self.assertTrue(end_got)
        self.assertIsNone(end_chunk)


if __name__ == "__main__":
    unittest.main()
