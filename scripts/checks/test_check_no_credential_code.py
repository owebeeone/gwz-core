"""Tests of check_no_credential_code.py."""
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check_no_credential_code.py")


class NoCredentialCode(unittest.TestCase):
    def check(self, *names: str) -> subprocess.CompletedProcess[str]:
        entries = (f'[[package]]\nname = "{name}"\nversion = "1.0.0"\n' for name in names)
        with tempfile.TemporaryDirectory() as folder:
            lock = Path(folder) / "Cargo.lock"
            lock.write_text("\n".join(entries), encoding="utf-8")
            command = [sys.executable, str(SCRIPT), "--lock", str(lock)]
            return subprocess.run(command, check=False, capture_output=True, text=True)

    def test_the_real_lock_passes(self) -> None:
        command = [sys.executable, str(SCRIPT)]
        result = subprocess.run(command, check=False, capture_output=True, text=True)
        self.assertEqual((0, "no credential code: ok\n"), (result.returncode, result.stdout), result.stderr)

    def test_each_crate_that_could_sign_in_is_refused(self) -> None:
        for name in ("gwz-credentials", "gwz-http", "gwz-ssh", "gwz-winauth", "openssl-sys",
                     "libssh2-sys", "russh", "rustls"):
            result = self.check("gwz-core", "gwz-connect", name)
            self.assertEqual(1, result.returncode, name)
            self.assertIn(f"gwz-core depends on {name}", result.stderr)

    def test_the_seam_and_names_that_only_begin_alike_pass(self) -> None:
        result = self.check("gwz-core", "gwz-connect", "gwz-process", "gwz-git2", "ringbuffer")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_a_lock_that_cannot_be_judged_is_no_pass(self) -> None:
        self.assertEqual(2, self.check("another").returncode)


if __name__ == "__main__":
    unittest.main()
