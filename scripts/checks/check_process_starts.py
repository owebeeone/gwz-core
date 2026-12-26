#!/usr/bin/env python3
"""Production code starts no process except through `gwz-process`.

Covers gwz-core and its crates, and the gwz-cli and gwz-py checkouts beside it
where there are any. It reads source text, so code for every platform is
checked on every platform. Tests, fixtures and build scripts may start what
they like. The one exception is gwz-py's `forall`, whose command stays with
Python's `subprocess`.
"""
from __future__ import annotations

import argparse
import ast
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# Below the folder that holds the checkouts.
RUST = ('{core}/src', '{core}/crates/*/src', 'gwz-cli/src', 'gwz-py/native/src')
PYTHON = 'gwz-py/src/gwz'
# A crate of fixtures, which nothing but tests depends on.
FIXTURES = 'crates/local-testrepo'
# Comments and literals, then what counts.
LEXEMES = re.compile(r'''//[^\n]*|(?P<block>/\*)|\b[bc]?r(\#*)".*?"\2|\b[bc]?"(?:\\.|[^"\\])*"|"(?:\\.|[^"\\])*"
    |b?'(?:\\(?:u\{\w*\}|x\w\w|.)|[^\\'\n])'|(?P<token>\w+|::|\S)''', re.S | re.X)
TEST_NAMES = {'tests', 'test_support'}
# The last two are git2's own helper code, which starts a shell. The connectors use gwz-credentials.
SYSTEM_CALL = re.compile(r'CreateProcess\w*|ShellExecute\w*|WinExec|posix_spawnp?|v?fork|exec[lv]\w*'
                         r'|credential_helper|CredentialHelper')
PYTHON_MODULES = {'subprocess', 'multiprocessing', 'pty', '_winapi', '_posixsubprocess'}
PYTHON_CALLS = re.compile(r'system|popen|startfile|posix_spawnp?|fork|forkpty|(exec|spawn)[lv]\w*|create_subprocess_\w+')
# Whatever they are called on, or imported from.
PYTHON_NAMES = {'subprocess_exec', 'subprocess_shell', 'ProcessPoolExecutor'}
# A new name for one of these would hide its calls.
RENAMED = PYTHON_MODULES | {'os', 'asyncio'}
PYTHON_EXCEPTION = ('cli_local.py', ['subprocess.Popen'])


def tokens(source):
    """Each token outside comments and literals, with where it is."""
    found, at = [], 0
    while lexeme := LEXEMES.search(source, at):
        at = lexeme.end()
        if lexeme['block']:
            depth = 1
            while depth and (edge := re.compile(r'/\*|\*/').search(source, at)):
                depth += 1 if edge[0] == '/*' else -1
                at = edge.end()
            if depth:
                break
        elif lexeme['token']:
            found.append((lexeme['token'], lexeme.start()))
    return found


def close(names, index):
    """The index after the bracket that closes the one at `index`."""
    pair, depth = {'{': '}', '[': ']', '(': ')'}, 0
    opening = names[index]
    while index < len(names):
        depth += (names[index] == opening) - (names[index] == pair[opening])
        index += 1
        if not depth:
            break
    return index


def production(source):
    """The tokens outside `#[cfg(test)]` items, and the modules those items declare."""
    items, index, kept, modules = tokens(source), 0, [], set()
    names = [name for name, _ in items]
    while index < len(items):
        if names[index:index + 4] != ['#', '[', 'cfg', '('] or not (
                names[index + 4] == 'test' or names[index + 4:index + 7] == ['all', '(', 'test']):
            kept.append(items[index])
            index += 1
            continue
        start = index = close(names, index + 1)
        while index < len(items) and names[index] not in ('{', ';'):
            index = close(names, index) if names[index] in ('(', '[') else index + 1
        if index < len(items) and names[index] == ';':
            modules.update(names[at + 1] for at in range(start, index) if names[at] == 'mod')
        index = close(names, index) if index < len(items) and names[index] == '{' else index + 1
    return kept, modules


def rust_starts(items):
    names = [name for name, _ in items]
    for index, (name, offset) in enumerate(items):
        if name in ('process', 'libc') and names[index + 1:index + 2] == ['as']:
            yield offset, f'{name} as'
        elif name in ('process', 'libc') and names[index + 1:index + 2] == ['::'] and index + 2 < len(names):
            what = names[index + 2]
            inside = names[index + 3:close(names, index + 2)] if what == '{' else [what]
            if name == 'libc':
                yield from ((offset, f'libc::{call}') for call in inside if call in ('system', 'popen'))
            elif {'Command', '*'} & set(inside):
                yield offset, 'std::process::Command'
            elif ('self', 'as') in zip(inside, inside[1:]):
                yield offset, 'process as'
        elif SYSTEM_CALL.fullmatch(name) and names[index - 1:index] != ['fn']:
            yield offset, name


def rust_violations(directory):
    files, excluded = {}, set()
    for path in sorted(directory.rglob('*.rs')):
        if TEST_NAMES & {path.stem, *path.relative_to(directory).parts}:
            continue
        source = path.read_text(encoding='utf-8')
        items, modules = production(source)
        files[path] = source, items
        base = path.parent if path.stem in ('lib', 'main', 'mod') else path.with_suffix('')
        for module in modules:
            excluded |= {base / f'{module}.rs', base / module}
    for path, (source, items) in files.items():
        if not excluded & {path, *path.parents}:
            for offset, what in rust_starts(items):
                yield path, source.count('\n', 0, offset) + 1, what


def python_violations(directory):
    for path in sorted(directory.rglob('*.py')):
        found = []
        for node in ast.walk(ast.parse(path.read_text(encoding='utf-8'))):
            if isinstance(node, ast.Import):
                found += [(node.lineno, f'import {name.name} as {name.asname}') for name in node.names
                          if name.asname and name.name in RENAMED or name.name == 'asyncio.subprocess']
            elif isinstance(node, ast.ImportFrom):
                found += [(node.lineno, f'{node.module}.{name.name}') for name in node.names
                          if node.module in PYTHON_MODULES or PYTHON_CALLS.fullmatch(name.name)
                          or name.name in PYTHON_NAMES
                          or node.module in RENAMED and name.name in ('*', 'subprocess')]
            elif isinstance(node, ast.Attribute) and node.attr in PYTHON_NAMES:
                found.append((node.lineno, node.attr))
            elif isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name):
                if node.value.id in PYTHON_MODULES or ast.unparse(node) == 'asyncio.subprocess' or (
                        node.value.id in ('os', 'asyncio') and PYTHON_CALLS.fullmatch(node.attr)):
                    found.append((node.lineno, f'{node.value.id}.{node.attr}'))
        if (path.relative_to(directory).as_posix(), [what for _, what in found]) != PYTHON_EXCEPTION:
            yield from ((path, line, what) for line, what in found)


def violations(root):
    for pattern in RUST:
        for directory in sorted(root.parent.glob(pattern.format(core=root.name))):
            if directory != root / FIXTURES / 'src':
                yield from rust_violations(directory)
    yield from python_violations(root.parent / PYTHON)


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', nargs='?', type=Path, default=ROOT)
    root = parser.parse_args(arguments).root.resolve()
    found = list(violations(root))
    for path, line, what in found:
        print(f'{path.relative_to(root.parent)}:{line}: {what}: start programs with gwz-process')
    if not found:
        print('process starts: only through gwz-process')
    return bool(found)


if __name__ == '__main__':
    sys.exit(main())
