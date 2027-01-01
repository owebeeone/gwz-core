# Restore exact recorded commits with `gwz materialize --lock`

**Open** · Behavior change · gwz-core and gwz-cli

## Problem

An explicit `gwz materialize --lock` can succeed while leaving members ahead
of their recorded commits. Users cannot reliably reproduce a workspace from
its lock after an upstream branch advances.

On Windows with GWZ 1.0.21, five members of `gwz-dev` landed 4–10 commits
ahead of the lock. Each matched its fetched `origin/main`. Repeating the
command returned success and left the same five commit differences.

## Reproduction

1. Publish a workspace whose lock records a member on `main` at commit A
   with `detached: false`.
2. Push commit B to the member's upstream `main` without updating the lock.
3. Run `gwz clone <workspace-url> checkout` and enter `checkout`.
4. Run `gwz materialize --lock`, then `gwz status`.

**Actual** — Both operations select B. Status reports `commit differs`.

**Expected** — Clone and bare `gwz materialize` attach to `main` at B.
Only explicit `gwz materialize --lock`
checks out A and leaves `main` at B. Status may report a detached HEAD
but should no longer report a commit difference for that member.

## Acceptance criteria

- [ ] Explicit `--lock` restores the recorded commit for both missing and
      already materialized members without rewriting the lock.
- [ ] Preserve a local branch pointing elsewhere by detaching at the
      recorded commit. Keep existing protections for uncommitted work.
- [ ] Bare `gwz materialize` and ordinary URL clones continue to follow
      upstream for tracking members. Detached members stay pinned in all
      three cases.
- [ ] Add regression tests verifying that clone and bare `gwz materialize`
      each select B, while two successive explicit `--lock` runs each
      restore A and leave the local branch at B.
- [ ] Update [REQ-081](../GWZRequirements.md#req-081-materialize),
      [GWZDesign.md](../GWZDesign.md), CLI help, the generated CLI reference,
      Quick Start, Concepts, and the clone and materialize command guides.

## Implementation note

The CLI currently maps both spellings to the same lock request. Preserve
whether the caller explicitly supplied `--lock` when passing the request
to gwz-core.
