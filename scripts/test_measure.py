"""Exercise the measurement protocol without a display or a Rove binary."""
import io
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import measure_gui as bench


class MeasurementTests(unittest.TestCase):
    def test_consumes_ready_and_scroll_separately_and_ignores_noise(self):
        reader = io.BytesIO(b"noise ROVE_BENCH_READY\nROVE_BENCH_READY\n"
                            b"ROVE_BENCH_SCROLL frames=30 median_us=120 p95_us=135 max_us=150\n")
        child = Mock()
        child.poll.return_value = None
        self.assertEqual(bench.wait_signal(child, reader, "ROVE_BENCH_READY", 1), "")
        payload = bench.wait_signal(child, reader, "ROVE_BENCH_SCROLL", 1)
        self.assertEqual(bench.scroll_metrics(payload, 30)["p95_us"], 135)
        with self.assertRaises(ValueError):
            bench.scroll_metrics(payload, 29)
        for value in ("nan", "-1", "200"):
            with self.assertRaises(ValueError):
                bench.scroll_metrics(payload.replace("135", value), 30)

    def test_timeout_and_early_exit_are_errors(self):
        child = Mock()
        child.poll.return_value = None
        with self.assertRaisesRegex(RuntimeError, "Timed out"):
            bench.wait_signal(child, io.BytesIO(), "ROVE_BENCH_READY", .001)
        child.poll.return_value = 1
        with self.assertRaisesRegex(RuntimeError, "unexpectedly"):
            bench.wait_signal(child, io.BytesIO(), "ROVE_BENCH_READY", 1)

    def test_even_burst_preserves_fixture(self):
        with tempfile.TemporaryDirectory() as name:
            folders = [Path(name) / side for side in ["left", "right"]]
            for folder in folders:
                folder.mkdir()
                (folder / "report.txt").write_text("original")
            bench.change_burst(folders, 2, 0)
            for folder in folders:
                self.assertEqual(list(folder.iterdir()), [folder / "report.txt"])
                self.assertEqual((folder / "report.txt").read_text(), "original")

    def test_medians_use_each_metric_and_ignore_outliers(self):
        data = [dict(ready_ms=40, idle=dict(cpu_pct=999)),
                dict(ready_ms=2000, idle=dict(cpu_pct=.8)),
                dict(ready_ms=50, idle=dict(cpu_pct=.1))]
        self.assertEqual(bench.median(data), dict(ready_ms=50, idle=dict(cpu_pct=.8)))

    @patch("measure_gui.subprocess.Popen")
    def test_failed_measurement_terminates_only_the_child(self, launch):
        child = launch.return_value
        child.poll.return_value = None
        with self.assertRaisesRegex(RuntimeError, "sample failed"):
            with bench.process(["example"], {}, "."):
                raise RuntimeError("sample failed")
        child.terminate.assert_called_once_with()
        child.wait.assert_called_once_with(timeout=5)
