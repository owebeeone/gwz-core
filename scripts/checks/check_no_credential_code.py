#!/usr/bin/env python3
"""gwz-core signs in to nothing: no crate that could is among its dependencies.

A connector (`gwz_connect::Connector`) reaches remotes and signs in, and the program that
uses gwz-core gives it one. So the lock of gwz-core and its crates, with what their tests
use, holds no crate that reads a credential, speaks a network protocol or encrypts for one.
That also shows that the fork of git2 is built without its features `https` and `ssh`, which
bring `openssl-sys` and `libssh2-sys`. That such a build has no client for `http://` and
`git://` either is for a test to show: `libgit2_reaches_no_network_by_itself`.
"""
from __future__ import annotations

import argparse
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REFUSED = re.compile(
    r"gwz-(credentials|http|pool|proxy|ssh|winauth)"
    r"|openssl.*|libssh2-sys|native-tls|schannel|security-framework.*|curl.*"
    r"|russh.*|pageant|ssh-.*|rustls.*|aws-lc-.*|ring|hyper.*|reqwest|ureq"
    r"|keyring.*|secret-service.*"
)


def refused(lock: str) -> list[str]:
    """The crates of the lock that have no place in gwz-core."""
    packages = {package["name"] for package in tomllib.loads(lock)["package"]}
    if "gwz-core" not in packages:
        raise ValueError("this is not the lock of gwz-core")
    return sorted(filter(REFUSED.fullmatch, packages))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--lock", type=Path, default=ROOT / "Cargo.lock")
    try:
        found = refused(parser.parse_args().lock.read_text(encoding="utf-8"))
    except (OSError, ValueError, KeyError) as error:
        print(f"no credential code: cannot be checked: {error}", file=sys.stderr)
        return 2
    for name in found:
        print(f"no credential code: gwz-core depends on {name}", file=sys.stderr)
    if not found:
        print("no credential code: ok")
    return bool(found)


if __name__ == "__main__":
    sys.exit(main())
