# GWZ Workspace

This repository is managed by GWZ, a multi-repository workspace tool.

For workspace-wide status, staging, and commits, use `gwz status`, `gwz add`,
and `gwz commit`. Do not substitute per-repository Git loops.

## Workspace Integrity

All structural changes to the workspace must be performed via the `gwz` CLI.
Direct text-based edits to `gwz.conf/` are strictly forbidden — gwz records a
digest of these files when it writes them, and refuses any structural command
that finds an uncommitted hand edit.

- **Never manually edit `gwz.conf/gwz.yml`, `gwz.conf/gwz.lock.yml`, or anything else under `gwz.conf/`.** These files are the authoritative, system-managed state of the workspace.
- To add, remove, or re-point member repositories, use `gwz repo <add|clone|create|detach|attach|sync>`.
- There is no rename or move verb. To relocate or rename a member, `gwz repo detach` it and then re-add it at the new path or name.
- This ensures `gwz.lock.yml` and `gwz.yml` stay synchronized with the actual filesystem state.
- If you have already hand-edited these files, revert the edit and run the equivalent `gwz` command. To accept the current on-disk state instead, run `gwz init --update --force`.
- Add `--commit` to commit the accepted configuration and updated bootstrap files together; unrelated staged work stays staged.
- Note that `--force` there authorizes two things at once: overwriting a locally edited `AGENTS_GWZ.md` and accepting the current `gwz.conf` state. Use it deliberately.
- **Never manually edit this file.** It is system-managed. Change agent instructions via the `gwz` template and `gwz init --update`.

## Searching a Workspace

Member repositories are listed in the root repository's `.git/info/exclude`, so
`rg`, `fd`, `ag` and any other tool that honours git ignore rules walks past
every member when run from the workspace root. `rg pattern .` reports no
matches and does not say that members were skipped.

- **Do not search the workspace with `rg` from the root.** A zero-hit search there is inconclusive: a silent skip reads exactly like an absent symbol.
- Search every repository with `git grep`, run once per repository by GWZ:

  ```sh
  gwz --target @all forall -- git grep -n -I 'pattern'
  ```

  `--target @all` includes the root repository; without it only the members are searched. `git grep` exits 1 when a repository has no match, so the closing `N/M failed: ...` line lists the repositories with no match, not errors; `forall` still runs every repository.
- Each repository's results follow its `=== <path> ===` banner, with paths relative to that repository. Add `-- '*.rs'` (any pathspec) after the pattern to narrow by file.
- To search one member, `cd` into it and use `rg` or `git grep` there. `rg -uu` from the root reaches the members too, but it also searches ignored build output (`target/`, `node_modules/`), so it is slow and noisy.

Install `gwz` from the latest release:

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/owebeeone/gwz-cli/releases/latest/download/gwz-installer.sh | sh
```

Or install from source:

```sh
cargo install gwz
```

If the workspace is not cloned yet:

```sh
gwz clone <workspace-git-url> [directory]
```

If this root repository is already cloned:

```sh
gwz materialize --lock
gwz status
```

Docs:

- `gwz --help`
- Quick Start: https://owebeeone.github.io/gwz-cli/QuickStart/
- Full documentation: https://owebeeone.github.io/gwz-cli/
- Claude Code worktree hooks (whole-workspace lanes, gwz 1.0.14 or later): https://owebeeone.github.io/gwz-cli/ClaudeCode/
