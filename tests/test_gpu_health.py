#!/usr/bin/env python3
import importlib.util
import os
import tempfile
import threading
import unittest
import warnings
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('screentra_gpu_health', ROOT / 'player-client/scripts/screentra-gpu-health.py')
gpu = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(gpu)


class GpuHealthTests(unittest.TestCase):
    def test_subprocess_output_is_bounded(self):
        class FakeProcess:
            def __init__(self, payload):
                self.stdout, stdout_writer = self._pipe()
                self.stderr, stderr_writer = self._pipe()
                self.returncode = None
                self.killed = False
                self.writer = threading.Thread(
                    target=self._write_output,
                    args=(stdout_writer, stderr_writer, payload),
                    daemon=True,
                )
                self.writer.start()

            @staticmethod
            def _pipe():
                read_fd, write_fd = os.pipe()
                return os.fdopen(read_fd, 'rb'), write_fd

            def _write_output(self, stdout_fd, stderr_fd, payload):
                try:
                    for offset in range(0, len(payload), 4096):
                        os.write(stdout_fd, payload[offset:offset + 4096])
                except OSError:
                    pass
                finally:
                    for fd in (stdout_fd, stderr_fd):
                        try:
                            os.close(fd)
                        except OSError:
                            pass


            def poll(self):
                return -9 if self.killed else self.returncode

            def kill(self):
                self.killed = True
                self.returncode = -9

            def wait(self, timeout=None):
                self.writer.join(timeout)
                if self.writer.is_alive():
                    raise TimeoutError('fake process writer did not finish')
                if not self.killed:
                    self.returncode = 0
                return self.returncode

        oversized = b'x' * (gpu.MAX_SUBPROCESS_OUTPUT_BYTES + 100)
        process = FakeProcess(oversized)
        with mock.patch.object(gpu.subprocess, 'Popen', return_value=process):
            rc, stdout, stderr = gpu._run(['fake-command'], timeout=2)
        self.assertEqual(rc, 127)
        self.assertEqual(stdout, '')
        self.assertTrue(stderr)
        self.assertLessEqual(len(stderr.encode('utf-8')), gpu.MAX_SUBPROCESS_OUTPUT_BYTES)
        self.assertTrue(process.killed)
        self.assertTrue(process.stdout.closed)
        self.assertTrue(process.stderr.closed)

    def test_subprocess_output_at_limit_passes_through(self):
        payload = b'x' * gpu.MAX_SUBPROCESS_OUTPUT_BYTES
        read_fd, write_fd = os.pipe()
        stdout = os.fdopen(read_fd, 'rb')
        writer = threading.Thread(
            target=lambda: (os.write(write_fd, payload), os.close(write_fd)), daemon=True
        )
        writer.start()
        stderr_read, stderr_write = os.pipe()
        stderr = os.fdopen(stderr_read, 'rb')
        os.close(stderr_write)
        process = mock.Mock(stdout=stdout, stderr=stderr, returncode=0)
        process.poll.return_value = 0
        process.wait.return_value = 0
        with mock.patch.object(gpu.subprocess, 'Popen', return_value=process):
            rc, actual_stdout, actual_stderr = gpu._run(['fake-command'], timeout=2)
        self.assertEqual((rc, actual_stdout, actual_stderr), (0, payload.decode(), ''))
        self.assertTrue(stdout.closed)
        self.assertTrue(stderr.closed)

    def test_live_oversized_probe_closes_pipes(self):
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter('always', ResourceWarning)
            returncode, stdout, stderr = gpu._run(['yes', 'x'], timeout=2)
        self.assertEqual(returncode, 127)
        self.assertEqual(stdout, '')
        self.assertTrue(stderr)
        self.assertFalse(
            any(issubclass(item.category, ResourceWarning) for item in caught)
        )

    def test_gpu_records_are_bounded(self):
        lines = '\n'.join(f'00:{index:02x}.0 VGA compatible controller: ' + ('x' * 500) for index in range(20))
        with mock.patch.object(gpu.shutil, 'which', return_value='/usr/bin/lspci'), mock.patch.object(gpu, '_run', return_value=(0, lines, '')):
            records = gpu.pci_gpus()
        self.assertLessEqual(len(records), gpu.MAX_GPU_RECORDS)
        self.assertLessEqual(len(records[0]['name'].encode('utf-8')), gpu.MAX_GPU_NAME_BYTES)

    def test_sysfs_reads_are_bounded(self):
        with tempfile.NamedTemporaryFile() as temp:
            temp.write(b'x' * (gpu.MAX_FILE_READ_BYTES + 100))
            temp.flush()
            self.assertLessEqual(len(gpu._read(Path(temp.name)).encode('utf-8')), gpu.MAX_FILE_READ_BYTES)


if __name__ == '__main__':
    unittest.main()
