# Whisperbook Conductor

Independent Rust book authority and pure semantic script planner, version 1.1.6.
It has no processor implementation dependencies, shared runtime, inference model
or worker database access. Portable interfaces retain Whisperbook wire v1.1.0
and add opt-in v1.2.0 Script windows.

```sh
cargo test --locked
cargo build --release --locked
target/release/whisperbook-conductor describe
target/release/whisperbook-conductor --store ./artifacts execute < invocation.json
target/release/whisperbook-conductor --db ./books.db --store ./artifacts command < command.json
target/release/whisperbook-conductor --db ./books.db observe book-1 0
target/release/whisperbook-conductor --db ./books.db work book-1
```

`conductor.plan` reads one Invocation from stdin and emits NDJSON events only on
stdout. It derives source-ordered utterances from the accepted reading,
segmentation, attribution and voice assignment inputs. Its advertised default
profile is pure and has empty settings/model assets. Unsupported operations,
profiles, settings, required features and unenforceable memory limits fail
explicitly. The library execution context provides cancellation and byte/time
limits; hosts own process isolation and hard memory enforcement.

`conductor.plan_window` version 1 is opt-in through
`conductor.script_windows.v1`. It emits an ordinary Script v1 with at most 64
utterances and 131072 canonical UTF-8 bytes, plus a `script_fragment` manifest
binding the complete original input references and canonical chapter ordinals.
The execution profile remains version 1.0.0; the package version does not alter
legacy pinned planner derivations. Window planning accepts version-1 inputs only.

After accepting the four planning inputs and required Cast mappings, use
`adopt_script_fragment {fragment,input_artifacts}` to merge disjoint windows.
Exact manifests are idempotent; conflicting overlaps and stale bases reject
atomically. A final tail does not complete chapter coverage. Every placement
keeps its exact effective window Script; later windows retain earlier takes,
heard evidence, corrections and sounding playback. Automatic playback and
contiguous readiness stop at missing coverage; explicit distant seeks remain
available. Explicit reading/analysis/assignment updates invalidate old coverage
while retaining its historical evidence.

The local `call` / C JSON surface provides `head` (snapshot version 3), `page`
and `command_bounded`. Pages have revision-bound structured cursors, at most 64
complete rows, and a 131072-byte maximum for the complete canonical success
envelope. Revision changes and expired cursors return explicit reset responses;
an indivisible oversized row returns `resource_exhausted`. Bounded command
acknowledgements point to the complete original receipt in CAS, published and
budget-checked before the SQLite commit. Window books reject legacy full
`observe`/`work`; whole-Script books retain their existing snapshot and receipt
bytes. Known fragment-inner Scripts and whole replacements of window chapters
must use manifest adoption. An unmarked Script with no known manifest retains
legacy acceptance rules.

The head's nullable `planning_locator {chapter_id,ordinal}` preserves the exact
pending planning gap after restart, separately from covered `playback_locator`.
It names an uncovered ordinal in a current selected window basis, or ordinal
zero of a selected pending chapter. Invalidated bases fall back to pending
chapter zero; covered resume and explicit covered seeks clear the planning wait.

Only `conductor.plan_window` advertises `grants.dereferenced.v1`. The capability
accepts and verifies the four direct planning artifacts once, without
traversing their transitive source/Cast graph. Full references, hashes, byte
lengths, JSON envelopes, canonical encoding and complete planner semantics are
still checked. The pinned pure profile has no model assets. Full-closure grant
supersets are accepted without reading unused objects. The capability token is
never placed in `required_features`; `conductor.plan` retains its existing
full-closure path.

`accept_artifacts` verifies all supplied roots with one command-local graph
keyed by complete artifact references. Shared dependencies are checked once;
future supplied-root JSON may be reused under a 128 MiB conservative ownership
budget. Cache bypass or eviction rechecks root bytes, and every new command
starts fresh. Existing root documents, native book state and transitive inputs
remain book-sized; this is not a process-memory limit or an authority cache.

The book capability `conductor.utterance_anchor.v1` permits
`page(utterances)` with `anchor_logical_utterance_id` instead of a cursor.
An anchored page starts at that exact current covered row and returns
`resolved_cursor` with its actual offset in the requested filter. A missing or
obsolete anchor returns the explicit `anchor_missing` reset; stale revisions
retain `revision_changed`. The complete response, including the resolved
cursor, stays within the existing item/byte budgets. The capability is never
placed in processor request `required_features`; nonanchored pages are unchanged.

Decoded immutable JSON may be reused in a process-local 128 MiB owned-DOM/key
FIFO. Every access still reads fresh bytes and checks the full grant/reference,
length and SHA-256 before any cache hit; only completed envelope/JCS-valid
content is retained, and callers receive independent values. Oversized DOMs
are not retained; a bounded full-reference marker can retain the completed
canonical-byte proof. Marker hits still parse freshly verified bytes and check
their header, while skipping repeated JCS serialization. Keys that exceed the
budget bypass both forms of reuse. Command-local voice metadata/bindings are independently
bounded and never retain book decisions. Take/timing closure checks share only
one command's verified dependency proof, and no-text overlays avoid cloning the
ReadingBook. These optimizations do not change validation policy, wire output,
execution profiles or the separate Android latency/memory acceptance boundary.
Command-local graph and anchor verification can borrow the already loaded
ReadingBook only after its complete canonical bytes match a freshly authorized,
length/hash-checked artifact at the original read point. Mismatched seeds and
seeds with normalization-sensitive numbers fall back to decoding those same
fresh bytes. This avoids a second large ReadingBook
DOM without changing the persisted state or retaining authority decisions.

These bounds apply to delivered JSON and selected planner output. Native book
state and required verified input artifacts may still grow with the book;
full command results remain available in receipt artifacts. Voice v1.1
prepare/synthesize operations and model selection are unchanged. Device latency,
speech quality and peak Android memory require separate host acceptance.

Artifacts live at `STORE/objects/SHA256`. Reads verify the complete reference
tuple, bytes, canonical JSON and all transitively declared grants. JSON is RFC
8785 canonicalized. Writes are atomic, durable and never replace existing
different bytes. Android uses `renameat2(RENAME_NOREPLACE)` because its app-data
SELinux policy disallows hard links. Local paths configure adapters only.

## Durable authority

The library exposes `Conductor::command(BookCommand)` and
`Conductor::observe(book_id, cursor)`. SQLite stores book decisions, receipts and
events in one transaction with WAL and FULL synchronization. Commands have this
envelope; payloads are closed objects:

```json
{"command_id":"pause-1","book_id":"book-1","expected_revision":2,"type":"set_playback","payload":{"intent":"paused"}}
```

Command IDs are global durable idempotency keys. Reusing an ID with exactly the
same command returns its original receipt, including after process restart.
Changed payloads or expected revisions conflict. Rejected commands also have
durable receipts. A new attempt with changed intent needs a new ID.

The initial host flow is:

1. `open_book` with `source_snapshot`, a pinned Voice `profile` and full
   `input_artifacts` grants. Accept a `reading_book` and proposal artifacts using
   `accept_artifacts {artifacts,input_artifacts}`.
2. Accept candidate-to-logical-character mappings explicitly using `accept_cast
   {proposal,base_revision,characters:[{candidate_id,logical_character_id,aliases}]}`.
   The proposal's immutable `base_cast` must match the current cast snapshot;
   changing only its integer command revision cannot reconcile a stale proposal.
   Verified mention evidence is projected through its exact source map into
   immutable source anchors on accepted characters. Equal labels do not merge
   characters; bindings remain explicit host decisions. Evidence-free manual
   identities remain legal and carry no invented anchors.
3. Accept each planned `script` artifact. Use snapshot `script_refs[chapter_id]`
   for rendering; these refer to effective, corrected scripts. Snapshot `script`
   is the last accepted base input. Accepted utterance IDs are stable hashes of
   book/source placement, independent of worker completion order.
4. `work` first returns ordered `voice.prepare` dependencies. Accept the returned
   `render_request` artifact before synthesizing. This binds its verified actual
   voice/library/model/profile inputs to the canonical synthesis key; work then
   returns `voice.synthesize`. Before prepare, `key_phase` is `semantic`; after
   prepare it is `realized`. `semantic_key` is never a synthesis acceptance key.
5. `adopt_take` supplies `logical_utterance_id`, canonical `derivation_key`, `take`,
   optional `timing`, explicit full `input_artifacts` grants, and
   `quality:{accepted,diagnostic,reason}`. Adoption requires a previously bound
   prepared request, verified audio framing, realization coverage and exact
   take/audio timing binding. Diagnostic or rejected quality cannot be adopted.

Normal commands compare `expected_revision`. `adopt_take` deliberately permits
an older book revision when the current scoped canonical synthesis identity
still matches. Its key projects actual engine text, language, engine/preset/model
binding, pinned execution profile, effective output settings, bounded context,
variant and sorted required features. Whole-script hashes, logical/display IDs,
global book revisions, execution IDs and provenance hashes do not select compute.
Unrelated text edits preserve accepted valid takes. Already accepted takes with
the same canonical key may be reused after a new equivalent preparation.

## Corrections and listening

`correct {correction}` preserves its immutable original source anchor, quote,
context and history. Anchors index the original RawBook `source_text`, including
for EPUB/PDF captures whose original snapshot bytes are binary. Reconciliation
retains `attached`, `unplaced` or `ambiguous` placements rather than guessing.
The correction receipt commits before any new synthesis finishes.

Text corrections produce immutable ReadingBook/Script projections. Exact
`source_map` segments are clipped and shifted for unchanged bytes; edited spans
have explicit `correction_map` provenance. Original `raw_book`, `source_ranges`,
snapshot and correction anchors remain intact. Script ranges match projected
reading bytes. Role changes currently fail `unsupported_correction`; accepting
a new reading/segmentation is required for that behavior.

A speaker correction resolves the accepted character's explicit voice override
or its frozen candidate voice assignment. It can reuse an accepted suggestion
from an earlier chapter. Unknown speech uses the narrator choice unless it has
its own override; remapping a passage never inherits the previous speaker's
voice. A character without a frozen suggestion needs an explicit voice choice.

`set_voice`, `set_profile`, `reanchor`, `request_work`, `set_conditions`,
`set_alternatives`, `compact_events`, `set_listening_position`, `set_playback` and
`record_playback` are available. A profile changes only by explicit command;
installed model discovery cannot silently change desired identity. Alternatives
are metadata and do not trigger synthesis.

`set_chapter_selection {chapter_ids}` records the exact included chapters;
an empty array includes none. A legacy book with `chapter_selection:null`
includes all chapters. Skipping a chapter retains its prepared takes and passage
corrections. Including it again reuses valid audio without changing synthesis
identity. An already sounding utterance may finish before an exclusion takes
effect at its boundary.
Retained heading, note and furniture utterances default to skipped; explicit
passage inclusion can read them back, and undo restores their skipped default.

`undo_correction {correction_id}` marks a correction inactive and rebuilds the
effective view from accepted suggestions plus remaining live corrections. Its
source anchor and placement history remain in the durable record. Undo may
recover a previous exact take; an already inactive or unknown ID is rejected.
A fresh correction can edit the same original range after undo. Observations
emit snapshot schema version 2 with `chapter_selection` and correction `active`;
the observation envelope stays version 1. `describe` advertises
`conductor.chapter_selection.v1`, `conductor.undo_correction.v1`, and
`conductor.snapshot.v2` for client negotiation.

Corrections follow verified source-map endpoints through joined/dehyphenated
reading text. Source position wins over a repeated quote elsewhere. Changed
reading passages cannot play, prepare or adopt stale audio until their accepted
script placement agrees; unchanged passages remain valid.

Playback uses native-host sample-frame evidence. `set_listening_position` changes
position without marking skipped ranges heard. `record_playback` merges only
verified nonempty ranges on the named exact take. A voice correction pins the
currently sounding take through its utterance boundary and prioritizes the next
unheard utterance. Already heard material whose wanted audio changed remains queued after every
unheard item; listening evidence never suppresses required regeneration.
Supertonic profiles pinned to Voice 1.0.0 or 1.1.0 derive a stable retry seed
from the stored base seed and explicit variant; the stored profile and legacy
0.1.0 seed behavior remain unchanged. Piper variants add no seed control.
Prepared settings, including Piper speed/resampling/normalization, compare
canonically against the same captured execution profile. Adopted take sample
rates must match the prepared output timeline when its rate is declared.
Routine playback ticks should only record evidence. Seeking
within the same utterance retains and validates the pinned take's timeline;
changing utterance clears the pin. A later adopted replacement cannot supply
heard evidence while a different exact take remains pinned and sounding.
Pausing retains intent and the active take; late audio adoption never requests
autoplay. Readiness reports each gap separately and a contiguous ready count.

Chapters may be planned progressively or accepted out of order. Natural playback
waits at a selected spoken chapter whose script is not accepted, even when a later
chapter already has ready audio. A durable internal cursor survives restart and
resumes the missing chapter's first included unheard utterance when it arrives.
Appending a script preserves an existing position, sample frame and pinned take.
Explicit seeking may cross a planning gap and clears the wait; a later earlier
chapter cannot rewind that intentional seek. Excluded chapters and chapters
containing only default-skipped material do not create playback gaps. These
cursors remain internal; a waiting snapshot has a null logical position, zero
contiguous ready utterances and `can_play:false`.

Observations contain a full versioned snapshot, ordered events and a cursor.
After compaction, a too-old cursor receives `reset_required:true` with the current
snapshot. Command receipts are retained independently. The private bounded
scheduler supports priority changes and exact completion tokens. Execution leases,
attempt retries and fences belong to the Companion, not this database.

## Android and native hosts

`cargo build --target aarch64-linux-android --release` produces
`libwhisperbook_conductor.so` with a configured Android NDK linker. A static
library and normal Rust library are also built. The C header is
[`include/whisperbook_conductor.h`](include/whisperbook_conductor.h).

`wb_conductor_call(db_path, request_json)` accepts
`{"schema_version":1,"action":"command","store_path":"HOST_LOCAL","command":...}`,
or actions `observe` (`book_id,cursor`), `work` (`book_id`), `describe`, and
`execute` (`invocation`, `store_path`). The response is `{ok:true,result:...}` or
`{ok:false,error:...}`. Release its owned UTF-8 result exactly once with
`wb_conductor_free`. No Rust object layout crosses JNI/C. The CLI `call` command
uses the same dispatcher.

## Verification scope

Tests cover published authored EN/FR artifact graphs and canonical key vectors,
process restart, durable duplicate/conflicting commands, atomic correction
receipts, nonzero UTF-8 map offsets, binary source anchors, corrected source-map
provenance, stale and unrelated worker results, strict preparation binding,
quality/timing rejection, seek gaps, paused late audio, current-take pinning,
frozen cast bases, alternative metadata, cursor compaction and bounded scheduling.
Fixture PCM is synthetic and asserts host adoption policy only. It is not
speech-quality evidence. Native TTS and physical playback belong to host
integration validation. There is no claim of byte-deterministic model output.

Published contract fixtures are copied under `tests/fixtures`; they are data,
not a shared runtime or build dependency. No source checkout of another
Whisperbook implementation is needed to build or run this repository.

### Implementation release and planner identity

Implementation release 1.0.1 reduces temporary allocations for complete observations. Reading and script DOMs move from the owned loaded state into the snapshot after derived readiness and playback calculations; observation and C response envelopes likewise move their existing values. The full snapshot, events, cursor/reset behavior and public JSON schemas remain unchanged. This patch adds no reader-specific API and changes no command rollback behavior. The pure planner retains its published `adapter_version: "1.0.0"` execution profile, capability metadata and implementation provenance so pinned requests and script artifacts stay compatible.

Implementation release 1.0.2 avoids cloning the loaded book state before applying a command. Accepted state and events are still persisted only after successful validation; rejected receipts retain the original revision and cursor and leave the database row untouched. Artifact closure verification reads each JSON dependency once through the same grant, byte/hash, envelope and canonical JSON checks, followed by the same full dependency traversal. This introduces no shared book cache or validation shortcut. Planner execution profiles, provenance and artifact identities remain at the published 1.0.0 identity.

Implementation release 1.0.3 reuses verified immutable anchor inputs only within one `accept_cast` command. Full ArtifactRef keys retain schema/media/length distinctions; first-match ID and source-map indexes preserve original evidence order, duplicate behavior and errors. All source-map, UTF-8, quote, context and original-source checks remain in place for every anchor. A 128 MiB serialized-input and index budget evicts oldest entries or bypasses oversized entries without rejecting otherwise valid inputs; caller-owned immutable data stays valid after eviction. Cached data is discarded when the command returns, and subsequent commands verify bytes again. No anchors or evidence are dropped, and the published planner execution identity remains 1.0.0.
