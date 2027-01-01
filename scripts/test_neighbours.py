#!/usr/bin/env python3
"""Unit tests of scripts/neighbours.py, .github/checkout-neighbours.sh and what release.py asks of
them, against a stand-in index and repositories on this machine. No network."""

from __future__ import annotations

import contextlib
import functools
import http.server
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import neighbours  # noqa: E402
import release  # noqa: E402

LOCK = """version = 4

[[package]]
name = "gwz-core"
version = "1.0.0"
dependencies = [
 "gwz-ssh",
]

[[package]]
name = "gwz-ssh"
version = "0.1.0"

[[package]]
name = "gwz-libgit2-sys"
version = "0.18.8+1.9.7"

[[package]]
name = "url"
version = "2.5.4"
source = "registry+https://github.com/rust-lang/crates.io-index"
"""


def git(repo: Path, *args: str) -> str:
    identity = {f"GIT_{who}_{what}": "t@example.invalid" for who in ("AUTHOR", "COMMITTER") for what in ("NAME", "EMAIL")}
    command = ["git", "-C", str(repo), "-c", "commit.gpgsign=false", *args]
    return subprocess.run(command, check=True, capture_output=True, text=True, env={**os.environ, **identity}).stdout.strip()


def commit(repo: Path, text: str) -> str:
    if not repo.exists():
        repo.mkdir(parents=True)
        git(repo, "init", "-q", "-b", "main")
    (repo / "file").write_text(text, encoding="utf-8")
    git(repo, "add", "file")
    git(repo, "commit", "-q", "-m", text)
    return git(repo, "rev-parse", "HEAD")


class NeighbourTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.core = self.root / "gwz-core"
        shutil.copytree(ROOT / ".github", self.core / ".github")

    def pin(self, name: str, to: str) -> None:
        (self.core / ".github" / f"{name}.commit").write_text(f"# why\n{to}\n", encoding="utf-8")

    @contextlib.contextmanager
    def index(self, crates: dict[str, dict[str, bool]]):
        """crate -> version -> whether it was withdrawn."""
        for name, versions in crates.items():
            file = self.root / "index" / name[:2] / name[2:4] / name
            file.parent.mkdir(parents=True, exist_ok=True)
            lines = [json.dumps({"name": name, "vers": v, "yanked": y}) for v, y in versions.items()]
            file.write_text("\n".join(lines) + "\n", encoding="utf-8")

        class Quiet(http.server.SimpleHTTPRequestHandler):
            def log_message(self, *_args) -> None:
                pass

        handler = functools.partial(Quiet, directory=str(self.root / "index"))
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            yield f"http://127.0.0.1:{server.server_port}"
            server.shutdown()

    def refusal(self, call) -> str:
        said = io.StringIO()
        with contextlib.redirect_stdout(said), contextlib.redirect_stderr(said), self.assertRaises(SystemExit):
            call()
        return said.getvalue()

    def test_the_index_must_offer_the_very_version(self) -> None:
        crates = {"gwz-ssh": {"0.1.0": True, "0.1.1": False}, "gwz-libgit2-sys": {"0.18.8+1.9.7": False}}
        with self.index(crates) as index:
            self.assertEqual(["gwz-ssh 0.1.0"], neighbours.unpublished(LOCK, {"gwz-core"}, index))
            self.assertEqual(set(), neighbours.versions("gwz-pool", index))
        with self.assertRaises(OSError):  # An index that does not answer is not an empty one.
            neighbours.versions("gwz-ssh", index)

    def test_this_repositorys_own_packages_are_not_asked_for(self) -> None:
        own = neighbours.own_packages(ROOT)
        self.assertEqual(15, len(own))
        lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
        with mock.patch.object(neighbours, "versions", return_value=set()):
            missing = {crate.split()[0] for crate in neighbours.unpublished(lock, own)}
        self.assertFalse(missing & own)
        self.assertLessEqual({"gwz-git-url", "gwz-git2", "gwz-libgit2-sys"}, missing)

    def test_the_registry_form_of_every_manifest_has_no_neighbours_path(self) -> None:
        for manifest in [ROOT / "Cargo.toml", *ROOT.glob("crates/*/Cargo.toml")]:
            # The testkit has no version here: cargo leaves such a dev-dependency out.
            text = re.sub(r"(?m)^gwz-connect-testkit = .*\n", "", manifest.read_text(encoding="utf-8"))
            formed = neighbours.registry_form(text)
            self.assertIsNone(re.search(neighbours.NEIGHBOUR_PATH, formed))
            before, after = tomllib.loads(text), tomllib.loads(formed)
            for table in ("dependencies", "dev-dependencies"):
                for name, spec in before.get(table, {}).items():
                    if isinstance(spec, dict) and re.search("gwz-crates|gwz-git|git2-rs", spec.get("path", "")):
                        del spec["path"]
                    self.assertEqual(spec, after[table][name])

    def test_a_path_may_stand_last_and_must_have_a_version(self) -> None:
        formed = neighbours.registry_form('a = { version = "1", path = "../git2-rs" } # why')
        self.assertEqual('a = { version = "1" } # why', formed)
        for text in ('a = { path = "../git2-rs" }', '[dependencies.a]\npath = "../gwz-crates/a"'):
            with self.assertRaisesRegex(ValueError, "line"):
                neighbours.registry_form(text)

    def test_a_pin_that_is_not_the_locks_is_named(self) -> None:
        (self.root / "gwz.conf").mkdir()
        lock = "\n".join(
            f"  mem_{name}:\n    path: {name}\n    source_kind: git\n    commit: {letter * 40}\n    branch: main"
            for name, letter in (("git2-rs", "a"), ("gwz-core", "c"), ("gwz-crates", "b"), ("gwz-git", "e"))
        )
        (self.root / "gwz.conf" / "gwz.lock.yml").write_text(lock + "\n", encoding="utf-8")
        self.pin("git2-rs", "a" * 40)
        self.pin("gwz-crates", "b" * 40)
        self.pin("gwz-git", "e" * 40)
        self.assertEqual([], neighbours.unlike_the_lock(self.root, [self.core]))
        self.pin("gwz-crates", "d" * 40)
        [problem] = neighbours.unlike_the_lock(self.root, [self.core])
        self.assertIn(f"gwz-core pins gwz-crates at {'d' * 40}", problem)
        self.assertIn("b" * 40, problem)

    def test_checkout_gives_the_pinned_commits_and_the_release_accepts_only_those(self) -> None:
        old = {}
        for name in neighbours.NAMES:
            old[name] = commit(self.root / "served" / f"{name}.git", "pinned")
            commit(self.root / "served" / f"{name}.git", "newer")
            self.pin(name, old[name])
        served = (self.root / "served").as_uri() + "/"
        environment = {
            **os.environ,
            "GIT_CONFIG_COUNT": "1",
            "GIT_CONFIG_KEY_0": f"url.{served}.insteadOf",
            "GIT_CONFIG_VALUE_0": "https://github.com/owebeeone/",
        }
        script = ["bash", (self.core / ".github" / "checkout-neighbours.sh").as_posix()]
        subprocess.run(script, check=True, capture_output=True, env=environment)
        for name, pinned in old.items():
            self.assertEqual(pinned, git(self.root / name, "rev-parse", "HEAD"))
        self.assertEqual([], neighbours.not_at_pins(self.core))
        again = subprocess.run(script, capture_output=True, text=True, env=environment)
        self.assertNotEqual(0, again.returncode)
        self.assertIn("not touching it", again.stderr)
        commit(self.root / "git2-rs", "another")
        (self.root / "gwz-crates" / "file").write_text("changed", encoding="utf-8")
        with mock.patch.object(release, "REPO", self.core):
            message = self.refusal(lambda: release.assert_neighbours_released("unused"))
        self.assertIn(".github/git2-rs.commit names", message)
        self.assertIn("gwz-crates has changes that are not committed", message)

    def test_the_release_names_every_crate_that_is_not_published(self) -> None:
        for name in neighbours.NAMES:
            self.pin(name, commit(self.root / name, "pinned"))
        (self.core / "Cargo.lock").write_text(LOCK, encoding="utf-8")
        (self.core / "Cargo.toml").write_text('[package]\nname = "gwz-core"\n', encoding="utf-8")
        with mock.patch.object(release, "REPO", self.core), self.index({"gwz-ssh": {"0.0.9": False}}) as index:
            message = self.refusal(lambda: release.assert_neighbours_released(index))
        self.assertIn("  gwz-ssh 0.1.0\n  gwz-libgit2-sys 0.18.8+1.9.7\n", message)

    def test_only_a_neighbour_with_a_version_may_be_a_path_outside(self) -> None:
        for line, reason in (
            ('gwz-ssh = { path = "../gwz-crates/crates/gwz-ssh", version = "0.1.0" }', None),
            ('gwz-ssh = { path = "../gwz-crates/crates/gwz-ssh" }', "has no version"),
            ('taut = { path = "../taut", version = "1" }', "../taut"),
        ):
            (self.core / "crates" / "a").mkdir(parents=True, exist_ok=True)
            (self.core / "crates" / "a" / "Cargo.toml").write_text("[package]\n", encoding="utf-8")
            manifest = f"[dependencies]\n{line}\n[dev-dependencies]\n"
            manifest += 'kit = { path = "../gwz-crates/crates/kit" }\n'
            (self.core / "Cargo.toml").write_text(manifest, encoding="utf-8")
            with mock.patch.object(release, "REPO", self.core):
                if reason is None:
                    release.assert_only_neighbours_by_path()
                else:
                    self.assertIn(reason, self.refusal(release.assert_only_neighbours_by_path))


if __name__ == "__main__":
    unittest.main()
