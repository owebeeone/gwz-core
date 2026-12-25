#!/usr/bin/env python3
"""The process-start check finds each way to start one, in production code only."""
import contextlib
import importlib.util
import io
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    'process_starts', Path(__file__).with_name('check_process_starts.py'))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


class ProcessStarts(unittest.TestCase):
    def found(self, files):
        """`file: what` for each violation in a folder of checkouts made of `files`."""
        with tempfile.TemporaryDirectory() as folder:
            parent = Path(folder).resolve()
            (parent / 'gwz-core/src').mkdir(parents=True)
            for name, text in files.items():
                (parent / name).parent.mkdir(parents=True, exist_ok=True)
                (parent / name).write_text(text)
            with contextlib.redirect_stdout(io.StringIO()):
                failed = check.main([str(parent / 'gwz-core')])
            found = [f'{path.relative_to(parent).as_posix()}:{line}: {what}'
                     for path, line, what in check.violations(parent / 'gwz-core')]
            self.assertEqual(failed, bool(found))
            return found

    def test_each_rust_way_is_found_in_every_repository_and_on_every_platform(self):
        for text, what in [
            ('use std::process::Command;', 'std::process::Command'),
            ('use std::process::{ExitCode, Command as Start};', 'std::process::Command'),
            ('use std::{io, process::*};', 'std::process::Command'),
            ('fn f() { std::process::Command::new("git"); }', 'std::process::Command'),
            ('#[cfg(windows)] fn f() { CreateProcessW(); }', 'CreateProcessW'),
            ('fn f() { unsafe { libc::fork() }; }', 'fork'),
            ('fn f() { git2::Cred::credential_helper(c, u, None); }', 'credential_helper'),
            ('use std::process as p;', 'process as'),
            ('use std::{io, process as p};', 'process as'),
            ('use std::process::{self as p, exit};', 'process as'),
            ('fn f() { unsafe { libc::system(c) }; }', 'libc::system'),
            ('use libc::{c_int, popen};', 'libc::popen'),
            ('use libc as c;', 'libc as'),
        ]:
            for name in ['gwz-core/src/a/b.rs', 'gwz-core/crates/x/src/lib.rs',
                         'gwz-cli/src/main.rs', 'gwz-py/native/src/lib.rs']:
                self.assertEqual(self.found({name: '\n' + text}), [f'{name}:2: {what}'], text)

    def test_tests_comments_and_other_commands_are_left_alone(self):
        start = 'use std::process::Command;'
        self.assertEqual(self.found({
            'gwz-core/src/lib.rs': f'''
                // {start}
                /* /* */ {start} */ const C: char = '"'; const R: &str = r#"" {start}"#;
                #[cfg(test)] mod checks;
                #[cfg(all(test, unix))] mod inline {{ {start} }}
                use clap::Command; use std::process::{{self, exit}}; use a::system as b;
                fn f() {{ Command::new("std::process::Command"); std::process::exit(1) }}''',
            'gwz-core/src/checks.rs': start,
            'gwz-core/src/checks/more.rs': start,
            'gwz-core/src/x/tests/y.rs': start,
            'gwz-core/tests/z.rs': start,
            'gwz-core/crates/local-testrepo/src/lib.rs': start,
        }), [])

    def test_code_after_a_test_item_is_production(self):
        text = '#[cfg(test)]\nuse a::B;\nuse std::process::Command;'
        self.assertEqual(self.found({'gwz-core/src/lib.rs': text}),
                         ['gwz-core/src/lib.rs:3: std::process::Command'])

    def test_python_may_start_only_the_forall_command(self):
        forall = 'import subprocess\nsubprocess.Popen(a)\n'
        local = 'gwz-py/src/gwz/cli_local.py'
        self.assertEqual(self.found({local: forall}), [])
        self.assertEqual(len(self.found({local: forall + 'subprocess.Popen(b)\n'})), 2)
        self.assertEqual(len(self.found({local: 'import subprocess\nsubprocess.run(a)\n'})), 1)
        for text in ['import subprocess\nsubprocess.Popen(a)', 'from subprocess import run',
                     'import subprocess as s', 'import os\nos.system(a)', 'import os\nos.execvp(a, b)',
                     'import asyncio\nasyncio.create_subprocess_exec(a)', 'from os import spawnlp', 'import os as o', 'from os import *', 'import asyncio as a',
                     'import asyncio\nasyncio.subprocess.create_subprocess_exec(a)', 'import asyncio.subprocess',
                     'from asyncio import subprocess', 'loop.subprocess_exec(a, b)', 'loop.subprocess_shell(a, b)',
                     'from concurrent.futures import ProcessPoolExecutor',
                     'import concurrent.futures\nconcurrent.futures.ProcessPoolExecutor()']:
            self.assertEqual(len(self.found({'gwz-py/src/gwz/other.py': text})), 1, text)


if __name__ == '__main__':
    unittest.main()
