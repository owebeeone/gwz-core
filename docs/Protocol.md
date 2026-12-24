# Protocol

The GWZ protocol is authored in `protocol/gwz.taut.py` and generated into Rust
types under `src/protocol/generated.rs`. The schema identity used by current
requests is `gwz.protocol/v0`.

## Service

The taut service is `GwzCore`. It contains unary request/response methods for
workspace operations, a log-shaped event stream, and an operation-result query.
See [MessageCatalog](MessageCatalog.md) for the generated method table.

Core service methods map to Rust handlers. `events.subscribe` and
`operation.result` model runtime observation of operation records.

Branch and stash are normal core service methods. `BranchRequest` supports
list/create/delete and current-attached-branch merge behavior. Clean branch
merges report the resulting commit per member; conflicted merges report
`BranchActionResult.conflicted` with per-member conflict paths and leave the
native Git merge state intact for user resolution. `StashRequest` supports
push/list/apply/pop/drop coordinated bundle behavior.

`clone_local_workspace` (`ActionKind` 27) and `local_family` (`ActionKind`
28) are the local clone family methods allocated 2026-09-05 for the LCM1.0c
checkpoint: `CloneLocalWorkspaceRequest` creates a named local clone
(`LocalCloneMode` verbatim/clean/bare), `LocalFamilyRequest` lists, disposes
or disbands family members (`LocalFamilyOp`, named `force_hazards`
waivers), and the optional `MergeRequest.local_source_name` (tag 9) selects
a family member as a merge source. `CloneWorkspaceRequest.url` stays
required. LCM1.0c follow-up 2 (operator rulings 2026-09-05) adds
`CloneLocalWorkspaceRequest.copy_source` (tag 6, the `--from <name|path>`
selector; refused as unsupported until LCM3.2), the `gwz local list`
payload `LocalFamilyResponse.members` (a list of `LocalFamilyMemberEntry`:
`name`, `kind`, `recorded_state`, `observed_state`, `path`, optional
`last_error`, whose enums `LocalMemberKind`, `LocalMemberState` and
`LocalObservedState` mirror the pure family model one-for-one) and
`GwzErrorCode.unknown_local` (62), the family-only merge miss. LCM1.0c
follow-up 3 (operator ruling 2026-09-06) adds `LocalFamilyResponse.root_path`
(tag 3, optional): the family root's path as core observed it, present
exactly when `members` is, so a driver joins it with each member's
root-relative `path` instead of guessing the root. LCM1.1 fix 1 (lane C,
2026-09-06) adds four `GwzErrorCode` members for the local-create outcomes
the wiring had folded into `unsupported_operation` and `io_error`:
`unsupported_source_layout` (63, a design §4.0 hazard refused before
reservation), `copy_failed` (64), `source_drift` (65) and
`destination_incomplete` (66, a failed completion rule or a cancelled
install, the row and directory retained); `docs/ErrorCatalog.md` carries
the causes and recoveries. LCM1.2 (lane C, 2026-09-06) adds two more for
the family merge's import outcomes: `pairing_mismatch` (67, the two
workspaces cannot be paired, as narrowed on 2026-10-04 below; refused before
any fetch) and
`import_incomplete` (68, the import stopped before the engine was entered;
the retained import refs are named). LCM2.1/LCM2.2 (lane C, 2026-09-06)
adds three for ordinary disposal: `unwaived_hazard` (69, a known hazard
`--force` did not name; nothing removed), `unknown_evidence` (70, evidence
that could not be established; no force name waives it) and
`disposal_incomplete` (71, the removal stopped part-way; the row is
`disposing` and the remainder is named). Since LCM1.1 the verbatim local
create (`gwz local clone <name> [dest]` since the operator's 2026-09-06
surface ruling; `gwz clone --local` before it, removed without an alias),
`gwz local list`, `dispose --keep` and `disband` run end to
end, and since LCM1.2 so does `gwz merge --remote <name> [<ref>]` -- the
import through one retained `refs/gwz/local-imports/<transfer-id>` per
paired receiver, then one delegation to the public merge engine entry --
and since LCM2.2 ordinary `gwz local dispose <name>` deletes a lane whose
history is verifiably preserved elsewhere and refuses every other; the
other modes and operations still refuse `unsupported_operation` before any
effect. The product contract is the gwz-dev
`dev-docs/GwzLocalCloneDesign.md`.

GwzLaneCleanFixes R20/R21 (`dev-docs/GwzLaneCleanFixes.md` §3.6, 2026-09-17)
adds four optional fields for lanes made by tools, and nothing else:
`CloneLocalWorkspaceRequest.owner` (tag 8) is the caller's opaque token, at
most 128 bytes of `[A-Za-z0-9._:-]`, recorded on the member row by the same
index write that reserves it, reported back as
`LocalFamilyMemberEntry.owner` (tag 7), never changed afterwards and never
interpreted by gwz; `CloneLocalWorkspaceRequest.wait_seconds` (tag 9) and
`LocalFamilyRequest.wait_seconds` (tag 6) keep retrying a busy family lock
until the deadline instead of refusing at once (a poll of the try-lock at a
short fixed interval; there is no blocking acquisition), and a wait that
wins rereads the index before acting, so the `list` op -- which takes no
lock -- accepts the field without effect. Recording an owner needs the
family index's format 2 (`gwz.local-family/v2`, format 1 plus the optional
per-row `owner`): a gwz that reads v2 reads v1 unchanged and writes v2 on
its first write of any kind, and an older gwz refuses a v2 index as a whole
with a refusal that names the minimum gwz version reading it. The reserved
`CloneLocalWorkspaceRequest` tag 7 stays reserved.

GwzOpenDecisions D1 (2026-09-18) carries that `--wait <secs>` to the last
family verb that lacked it, and adds one optional field:
`MergeRequest.wait_seconds` (tag 10). It is meaningful only together with
`MergeRequest.local_source_name` -- the family merge is the only merge that
takes the family lock -- so core refuses the field on an ordinary merge
(`invalid_request`) rather than accepting a wait that could never happen.
The semantics are the other verbs' exactly: a busy family lock is retried at
the same short fixed interval until the deadline, there is no blocking
acquisition, only `Busy` is retried, and a wait that wins rereads the family
index before resolving the source, so a merge that waited behind a create or
a dispose is answered by the index that operation left. `wait_seconds` of 0,
or absent, is the unchanged behaviour: one attempt, then `Busy`. The family
wrapper clears the field before delegating to the merge engine, which takes
its own workspace locks and never sees it.

A member only the receiving workspace's lock records (operator ruling
2026-10-04; gwz-dev `dev-docs/GwzLaneIssues.md` L11) -- typically one
registered after the lane was cloned -- changes no wire item. Reached only
through the default selection or `@all`, it is left out of the import and of
the delegated merge: it is never a `MergeRepoSummary` participant, and the
import summary in `ResponseMeta.message` names it `<path> (<id>): not in
source lane; unchanged`. A selection that names it by id or path is
`pairing_mismatch` (67) before any fetch. A member only the source lane
records, the same id at different recorded paths and the same id with a
different `source_id` still refuse `pairing_mismatch` whatever the selection.

GwzOpenDecisions D3 (2026-09-18) makes an `ls` listing answer for the
filesystem, and adds one optional field: `MemberEntry.note` (tag 6).
`MemberEntry.materialized` (tag 4) keeps its tag, its type and its
required-ness; what changed is what core computes for it. It used to echo the
workspace lock's own `materialized` flag, which is a claim about what the
workspace was told to have. `clone` of a workspace may quietly skip a private
member whose access is refused -- it removes the directory and rewrites no
lock, because a clone materializes a lock target -- so the lock goes on
recording a member that is not on disk. `materialized` is now observed: the
lock records the member AND its directory exists. Which rows are listed is
still the lock's decision, so no row appears or disappears and
`include_unmaterialized` is unchanged; a row the lock records but the
filesystem does not have is listed with `materialized: false` and `note`
saying why -- `private, skipped` for the quiet-clone case, otherwise
`recorded in the lock but absent on disk`. `note` is absent on every other
row, and is human text: report it, do not parse it. The quiet skip in `clone`
itself is unchanged -- no row, no event, no transport observation.

The `gwz fetch` verb (2026-09-18, gwz-cli dev-docs/GwzFetchPlan.md) allocates
one service method, `GwzCore.fetch`, one `ActionKind` member, `fetch` (the next
additive slot, 30), one enum, `FetchResult`, and three messages,
`FetchRequest`, `FetchResponse` and `FetchRepoSummary`. Nothing existing
changed.

`FetchRequest` carries `meta` and nothing else. It deliberately has no
counterpart to `PushRequest.remote_check`: `push`'s `changed` default exists so
that a push with nothing to publish need not connect, and a fetch that does not
connect has answered nothing, so `always` is the only meaning this verb has.
A caller that wants a particular remote sends it in `meta.policy.remote`, as
`pull` does; a request-level `remote` field is a later phase.

`FetchResponse.repos` is one `FetchRepoSummary` per selected repository, in the
same order as `response.members`. `result` is `updated` when the
remote-tracking ref moved, `unchanged` when it did not, `no_upstream` when the
repository has no fetch remote or no attached branch to track, and `failed`
when the remote refused or the fetch errored. `before` and `after` are that
tracking ref's object ids around the fetch (`before` absent when the ref did
not exist yet); `upstream` is its full ref name; `ahead` and `behind` count the
current branch against `after`. Every field but `member_id`, `member_path`,
`source_kind` and `result` is optional, and a `no_upstream` row may carry
nothing beyond the remote it would have used.

`fetch` integrates nothing and writes no workspace artifact -- no lock, no
manifest, no boundary sync -- so it is not gated by an open merge.

Git paths are byte strings and are not guaranteed to be UTF-8. Conflict-path
fields retain ordinary printable UTF-8 unchanged. A path requiring escaping is
double-quoted; quotes, backslashes, and familiar control bytes use backslash
escapes, while invalid bytes use uppercase `\xNN`. These values are stable
diagnostics for human and machine output, not UTF-8 path selectors that can
necessarily be passed back to an operating-system API.

## Transport

The message boundary is intentionally transport-neutral. A caller can use the
generated types in-process, or place a bridge between the client and a
`gwz-core` host. The host can run in another process or on another machine as
long as it has access to the workspace being operated on.

Generated messages have deterministic CBOR encoding through
`gwz_core::Cbor`, `gwz_core::encode`, and `gwz_core::decode`. Taut's IR-driven
JSON codec provides a language-neutral JSON representation of the same
messages. A JSON bridge can therefore accept a service method plus its request
message, dispatch it to core, and return response, event, and operation-result
messages without parsing CLI output or reproducing command behavior.

Use the Taut schema-driven JSON rules rather than ad hoc object serialization;
enum values, integers, byte fields, optional values, and future unknown fields
must retain their protocol meaning.

`gwz-core` does not itself define an HTTP endpoint, daemon, authentication
scheme, or deployment topology. The embedding application owns those choices.
This separation is deliberate: core defines workspace semantics and messages,
while the transport defines how a remote or local client reaches them.

Transport bridges should preserve:

- service and method names;
- request and response message names;
- `RequestMeta.request_id`;
- `ResponseMeta.operation_id`;
- envelope aggregate status and per-member status;
- unknown-field behavior supplied by the taut runtime when crossing versions.

## Envelopes

Unary operation responses wrap `ResponseEnvelope` in an operation-specific
response struct. The envelope carries metadata, member records, and operation
errors. A successful transport call can still contain an operation-level
rejection or per-member failure.

## Events

`events.subscribe` streams `OperationEvent` values. Events carry operation id,
request id, sequence, timestamp, event kind, severity, optional member context,
optional error, optional attribution, and optional transfer progress.

## CLI-Local Exec Values

`ExecMode`, `ExecRequest`, `ExecResponse`, and `ExecResult` exist in the GWZ
schema for `gwz forall` machine output. They are not service methods and have no
`gwz-core` handler. The CLI lists members through `LsRequest`, executes child
processes locally, and can shape results with these types.

## Corpus

`protocol/corpus/golden.json` and `protocol/corpus/rust/vectors.rs` are
conformance artifacts for generated protocol encoding. They must be regenerated
when the taut schema changes. A stale generated protocol or corpus should fail
verification.

## Evolution

- Keep field tags stable.
- Do not reuse retired tags or names.
- Prefer additive optional fields.
- A new enum value is not additive for an older client: it refuses the whole
  response that holds one. `GwzErrorCode` 73 to 80, which say why a call to a
  remote failed, need a client generated from this schema or a later one.
- Regenerate bindings, corpus, and catalog after schema edits.
- Keep Rust API, protocol API, and workspace artifact schemas documented as
  separate contracts.
