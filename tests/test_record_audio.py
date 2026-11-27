from pathlib import Path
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


if __name__ == "__main__":
    unittest.main()
