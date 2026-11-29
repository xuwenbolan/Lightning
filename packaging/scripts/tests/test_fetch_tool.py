import hashlib
import io
import os
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

import support

SCRIPT = support.SCRIPTS / "fetch_tool.sh"


class FetchToolTest(unittest.TestCase):
    """Served from a file:// URL, so nothing leaves this machine."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.base = Path(self._tmp.name)
        self.archive = self.base / "tool.tar.gz"
        with tarfile.open(self.archive, "w:gz") as tar:
            data = b"#!/bin/sh\necho tool\n"
            member = tarfile.TarInfo("tool-1.0/bin/tool")
            member.size = len(data)
            member.mode = 0o755
            tar.addfile(member, io.BytesIO(data))
        self.sha = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        self.dest = self.base / "dest"

    def fetch(self, sha: str, *extra: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["bash", str(SCRIPT), self.archive.as_uri(), sha, str(self.dest), *extra],
            env={"PATH": os.environ["PATH"], "TMPDIR": str(self.base)},
            capture_output=True,
            text=True,
            check=False,
        )

    def test_an_archive_with_the_recorded_checksum_is_unpacked(self) -> None:
        done = self.fetch(self.sha, "1")
        self.assertEqual(done.returncode, 0, done.stderr)
        tool = self.dest / "bin/tool"
        self.assertTrue(os.access(tool, os.X_OK))

    def test_another_archive_is_not_unpacked(self) -> None:
        done = self.fetch("0" * 64)
        self.assertEqual(done.returncode, 1)
        self.assertIn(f"has SHA-256 {self.sha}, expected {'0' * 64}", done.stderr)
        self.assertFalse(self.dest.exists())

    def test_a_download_that_fails_is_an_error(self) -> None:
        self.archive.unlink()
        done = self.fetch(self.sha)
        self.assertNotEqual(done.returncode, 0)
        self.assertFalse(self.dest.exists())

    def test_usage(self) -> None:
        done = subprocess.run(["bash", str(SCRIPT)], capture_output=True, text=True, check=False)
        self.assertEqual(done.returncode, 2)
        self.assertIn("usage:", done.stderr)


if __name__ == "__main__":
    unittest.main()
