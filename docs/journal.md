# Journal

Dated project notes; older material moved here from the README.

## 2026-11-29: passages (1.5.0)

Supertonic says each take with falling energy, so a sentence said on its own sounds cut off; of
four renderings of one Amber passage the owner chose one speaker's sentences in one take, with the
silence trimmed ("3, merged", 2026-11-28). Design: `rune-whisperbook/docs/plan/2026-11-28-merged-passages-design.md`.

- Under the required feature `conductor.passages.v1`, `conductor.plan` and `conductor.plan_window`
  group the sorted rows of a chapter with one rule (`src/passages.rs`): a row joins the previous
  one's passage when both are in one block, have the same speaker kind, candidate, voice and (Script
  version 2) language, touch, and the passage stays within 400 bytes. A longer span stays alone.
- A passage of one span keeps the utterance id it had; several spans are keyed by their ids in order.
  The passage pauses 250 ms at its end, or 0 at a language cut inside a span, as its last row did.
- Under the feature the plan key's semantics are `whisperbook.conductor.plan_window.v2`; fragment
  adoption reads the rule from the manifest's plan key.
- Without the feature nothing changes. The contract's script-windows vectors pin the
  one-utterance-per-span sequence (a six-sentence narrator chapter), and every one of them still
  holds. The Android app always requires the feature.

Amber chapters 2–7 (the owner's phone book, Cast 1.8.0's answers), measured offline before the change:

| Rule | Utterances | Median bytes | p90 | Longest |
| --- | --- | --- | --- | --- |
| One per span | 4,556 | 40 | 104 | 625 |
| Passages, cap 400 bytes | 2,631 | 57 | 223 | 625 (one span) |

## 2026-11-27: former README

### Whisperbook Conductor

Independent Rust book authority and pure semantic script planner, version 1.4.8.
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
`conductor.script_windows.v1`. It emits an ordinary Script with at most 64
utterances and 131072 canonical UTF-8 bytes, plus a `script_fragment` manifest
binding the complete original input references and canonical chapter ordinals.
The execution profile remains version 1.0.0; the package version does not alter
legacy pinned planner derivations.

Window planning takes the inputs `conductor.plan` takes, under the same two
required features, which the operation advertises on itself and on its
profile entry beside the window token:

- `cast.chapter_slice.v1`: version-2 segmentation and attribution. Each is
  bound by recomputing the slice of its chapter from the request's
  `reading_book`; a slice that does not recompute is `invalid_input`. The
  slice is not read and needs no grant.
- `reading.block_language.v1`: a version-2 `reading_book`. The Script is then
  version 2, and so is the manifest that binds it.

The sequence a window cuts is exactly the one `conductor.plan` produces from
the same four inputs under the same features, including the split of a span
at a language boundary: one row per language run, each with its own id,
language and pause. A window may end between two parts of a split span;
parts are never merged or split further to fit a limit. The plan key keeps
its formula and its `semantics` string, and no version-1 plan key, manifest
or Script changes. Window planning never emits `read_as`.

The version of the Script and of the manifest is the version of the
`reading_book`: a version-1 reading yields version 1 of both, also with
version-2 analysis. Because the plan key holds the four references and not
the required features, the request must say what the references say, and a
request that does not is `invalid_input` before any feature is negotiated: a
version-2 segmentation or attribution without `cast.chapter_slice.v1`, a
version-2 reading without `reading.block_language.v1`, and a version-1
reading with `reading.block_language.v1`. The last rule is this operation's
alone; `conductor.plan` emits a Script version 2 under the token whatever the
reading. `cast.chapter_slice.v1` with version-1 analysis is valid and changes
no byte. Any other required feature, and an input version the operation does
not advertise, is `unsupported`.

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
bytes.

`head` and `page` also describe a book without windows as `work` and the
snapshot do. `page(work)` returns the voice work of `work` for the same
revision: the same rows in the same order (the order starts at the awaited
chapter while playback waits for one), with `required_features` on a
`voice.prepare` of a version-2 Script, and no row while the voice language
policy withholds voice work. `head` carries `voice_language_policy` when the
book has one, and `character_identity: true` when the book is switched to
character identity. `page(identity_proposals)` returns a switched book's
reached proposals in the snapshot's order and is empty for a book that is not
switched. `page(analysis_requests)` and `page(analysis_ready)` return the rows
of the work view's `analysis.requests` and `analysis.ready`; with a chapter
filter, the rows of that chapter. `page(candidate_bindings)` returns the rows
of `cast_snapshot.bindings`, which in a switched book is one row per candidate
and analysis. The `head` counts of these collections are the numbers of their
rows. A window book follows the same rules for the policy and for voice
work: `head` carries `voice_language_policy` (over a version-1 reading, only
once voice capabilities are recorded), `page(work)` is empty while that
policy withholds voice work, and a `voice.prepare` row on a version-2 Script
names `required_features`. Its proposals and analysis rows stay empty, since
a window book has neither character identity nor Conductor-planned cast
analysis. Known fragment-inner Scripts and whole replacements of window chapters
must use manifest adoption. An unmarked Script with no known manifest retains
legacy acceptance rules.

The head's nullable `planning_locator {chapter_id,ordinal}` preserves the exact
pending planning gap after restart, separately from covered `playback_locator`.
It names an uncovered ordinal in a current selected window basis, or ordinal
zero of a selected pending chapter. Invalidated bases fall back to pending
chapter zero; covered resume and explicit covered seeks clear the planning wait.

The head carries `playback_ended: true` while the story stands at its end, and
omits the member otherwise. A null place and null locators cannot say this:
they are the same in a book with no Script yet, at an uncovered gap and at the
end. The story is at its end when playback holds no line, a chapter was heard
through to its last frame, and going on from the persisted marks no selected
chapter has a line to play, a gap to wait at or a Script to wait for. A book
never played is therefore not at its end, nor is one waiting for the next
chapter's plan; a chapter left out does not hold the end back; skipped lines do
not prevent it. `set_listening_position` removes the member and reaching the
end again restores it. It is derived from persisted state, for whole and window
books alike, and is not in the full snapshot, whose shape is unchanged.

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
starts a new graph (what a process does not read twice is described below).
Existing root documents, native book state and transitive inputs remain
book-sized; this is not a process-memory limit or an authority cache.

From 1.4.1 a referenced JSON artifact that is not a supplied root is checked
from its bytes and never decoded into a DOM: after the grant, length and SHA-256
checks, one pass confirms that the bytes are exactly what decoding and RFC 8785
serialization would reproduce, checks the envelope, and lists the references
they name, in the order the decoded walk met them. Only that list stays alive
while those references are checked in turn, and one artifact's bytes at a time.
Bytes this pass does not read (not canonical, not an object, nested deeper than
100) are decoded as before, so every error is the one 1.4.0 gave. The same
check serves `verify_closure`, `verify_granted_closure` and `closure`. On a
2,390-page PDF, 1.4.0 held the closure of the cast candidates as decoded trees
(reading book 25 MB, mentions 16 MB, raw book 15 MB, segmentation 10 MB) and
ran out of mappings on a phone; `tests/verification_memory.rs` bounds a
synthetic long book's closure check to its largest artifact.

From 1.4.2 a book's stored state no longer holds its reading. Up to 1.4.1
every command decoded the whole reading from SQLite with the rest of the state
and encoded it back, and every read decoded it; a tree costs about 13 times
its bytes, so on a 2,390-page PDF (a 25 MB reading) each call took seconds on
an emulator. The state keeps the reading's reference (`reading_book`). The
database keeps the reading's canonical bytes once per book (`book_readings`),
written by the command that accepts the reading; the artifact store keeps them
where they were accepted. Most paths read a compact outline of the reading:
its chapters and their block ids, each block's role and text, the book's
languages. That covers `head`, the chapter page and counts, playback,
positions, takes, chapter selection, the voice language policy and window
coverage. The outline is parsed from the reading's bytes without building a
tree, after the length and SHA-256 checks, the first time a process needs it,
and is then shared within the process by the reading's full reference (the two
most recent readings). The decoded tree is loaded, from fresh bytes with the
same checks plus the envelope and canonical checks, only where it is read:
accepting a Script, corrections and their text projection, window planning,
Cast analysis, character identity, the full snapshot and `page(reading_blocks)`.
Bytes come from the artifact store when the host configures one, and from the
database otherwise, so a host without a store still reads its books. A state
stored by an earlier version keeps its reading inline and is read from there
until the next accepted command; that command copies the reading's bytes into
`book_readings` when they are, by length and digest, the accepted reading's,
and only then leaves the reading out of the state. A reading that cannot be
read fails the call with its error (`artifact_io`, `artifact_integrity`), with
no receipt and nothing stored; it is never taken for an absent reading. Wire
output, receipts, events and the contract are unchanged; the stored state row
differs only by its missing `reading` member. `tests/book_state_memory.rs`
bounds each call on a synthetic 3.3 MB reading by the same call on a 40-block
book: in a debug build 1.4.1 peaked 47 MB and took 189 ms per `set_playback`,
1.4.2 10 KB and 0.3 ms. A database written by 1.4.2 cannot be read by 1.4.1,
which finds no reading in the state.

After 1.4.3 a process verifies an unchanged artifact once. Every passage of a
book names the same closure, the book's JSON and the speech model's files, and
`accept_artifacts` and `adopt_take` each read and hashed all of it: on a
2,390-page PDF about 230 MB, and about 1.3 s a command on a phone. A command's
graph now takes a reference as verified, with its whole closure, when this
process verified every member before and each member's file is still the same
file: the same device, inode, length, modification time and change time of a
regular file, examined with one `lstat` and not read. Grants are not kept. The
command at hand must grant every member, and a closure with a member it does
not grant is verified in full, which gives that verification's error. A
changed, replaced, truncated or symlinked file is read and verified in full
again. An artifact is recorded when its bytes and everything it names were
verified, its file had been left unchanged for two seconds before it was read
and is unchanged after it. The two seconds are there because a filesystem
stamps files from a clock that ticks: a change made after a settled file was
read always carries a later time. The record holds at most 16,384 artifacts by
store path and full reference, the oldest out first, and no bytes, no decoded
JSON and no grant; where files have no such identity (not Unix) it holds
nothing. A root of the command is still read, since it is decoded, and so is
whatever a command reads for its content, such as a render request's Script
and realization map or a take's audio: `Store::read`, `json`,
`verify_closure`, `verify_granted_closure` and `closure` check bytes on every
call, as before. Results are unchanged: `src/verify_once_tests.rs` compares
every receipt, the stored rows and the bounded reads of two books, one of
which forgets the record before every call. `tests/verify_once_timing.rs`
(ignored; a release build on a laptop) sends ten passages over a synthetic
closure of 51 MB of JSON and 51 MB of model files: their twenty commands took
4,055 ms before, about 200 ms each, and 464 and 478 ms after (two runs), of
which the first command 231 ms and each later one 10 to 15 ms. Not yet
measured on a device.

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

#### Durable authority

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
2. Optionally accept characters explicitly using `accept_cast
   {proposal,base_revision,characters:[{candidate_id,logical_character_id,aliases}]}`.
   The proposal's immutable `base_cast` must match the current cast snapshot;
   changing only its integer command revision cannot reconcile a stale proposal.
   Verified mention evidence is projected through its exact source map into
   immutable source anchors on accepted characters. Each candidate is bound by
   its candidate id, as under wire 1.1.0, and a Script names only candidates
   whose id is bound. Evidence-free manual identities remain legal and carry
   no invented anchors. A book switched to character identity accepts a cast
   by anchored lines instead, takes `confirmed_merge` in an entry, and lets a
   Script name candidates nobody accepted (see "Character identity").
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

##### Forgetting a book

From 1.4.6 a host can delete a book for good. `describe` advertises the
capability-only token `conductor.forget_book.v1` on `conductor.plan`; it is
never accepted in a request's `required_features`. Two host actions go through
`wb_conductor_call`, each a closed request (`store_path` optional):

- `{"action":"forget_book","book_id":"b"}` removes, in one transaction, the
  book's state (`books`), its reading (`book_readings`), its events
  (`book_events`) and the receipts of its commands (`receipts`, matched by the
  `book_id` each receipt names). The result is
  `{"book_id","forgotten","rows":{"books","book_readings","book_events","receipts"}}`;
  `forgotten` says whether the book was held. Forgetting a book the database
  does not hold changes nothing and is not an error, so a host can retry it. A
  forgotten book is `book_not_found` to every read and to every command but
  `open_book`, so a late worker cannot bring it back.
- `{"action":"referenced_digests"}` returns `{"sha256":[...]}`: every run of
  exactly 64 lowercase hexadecimal characters written in the remaining rows of
  the four tables (states, readings and their digests, events, receipts),
  sorted, each once. It names every artifact those rows refer to, and may name
  other digests (derivation keys). It reads the rows as text, not as JSON trees.

The artifact store is shared by every book and by the host's model packs, and
it is the host's: the Conductor deletes no object. A host that reclaims objects
keeps at least each one named by `referenced_digests`, with what those objects
refer to in turn.

#### Cast analysis and language (proposed wire 1.2.0)

`set_cast_processor {profile,capabilities}` pins the Cast profile and its
`describe` output, which must validate as capabilities, name the profile's
adapter and version, and advertise the profile on all four Cast operations.
`work` then adds `analysis:{mode,requests,ready}`, each request
`{chapter_id|null,derivation_key,request}` with a complete dispatchable Request:
per chapter `cast.segment` and `cast.mentions`; then reconcile, which follows
the book. A book that is not switched to character identity gets one
`cast.reconcile` for the whole book (`chapter_id` null) over every chapter's
mention set, once all exist, and every chapter's `cast.attribute` uses its
candidates. A switched book gets, per chapter N in reading order, a
`cast.reconcile` over the mention sets of chapters 1..=N (its `chapter_id` is
N) and N's `cast.attribute` with those candidates. Chapter N's attribution
then uses nothing from beyond chapter N, and an edit in a later chapter
neither changes an earlier chapter's keys nor schedules work for it. Switching
a book changes the wanted keys from the next work view on: a result adopted
for a key that is still wanted stays adopted, and no result is converted. The mode is `chapter_slice` when segment,
mentions and attribute honour `cast.chapter_slice.v1` (on the pinned entry when
it lists `features`), read `chapter_slice` and version-2 segmentation, attribute
and reconcile read version-2 mentions, and outputs are version 2. Requests then
name the chapter's normative `chapter_slice`, so an unchanged chapter of a new
reading keeps its keys. Otherwise it is `whole_book` when the processor reads the
accepted reading_book version, else `unavailable` with `missing_input_versions`
and nothing planned. Grants are the operation's dereferenced set when it
advertises `grants.dereferenced.v1`, otherwise the full closure. In slice mode a
chapter's speaker corrections, and nothing else, reach its attribution as
`constraints` whose `logical_target_id` is the containing span id. `adopt_analysis
{operation_id,derivation_key,output,input_artifacts}` adopts a result only for a
currently wanted key whose version-2 slice recomputes from the accepted reading
(`mention_sets` compared as a set); anything else fails `stale_analysis`. Like
`adopt_take`, it may report an older book revision. `accept_cast` resolves
version-2 mention evidence by recomputing its chapter slice; evidence whose slice
no longer matches gives no anchor.

`conductor.plan` with `reading.block_language.v1` accepts reading_book v2 and
emits Script v2, splitting spans at language boundaries; without it Script v1
is unchanged. A request needs grants for its payload references only. A nested
reference that is granted as well is verified, so a full-closure grant list is
checked as before; one that is not granted is not opened. The operation does
not advertise `grants.dereferenced.v1`. `set_voice_capabilities
{capabilities}` records the pinned Voice adapter's `describe` output (rejected
unless it advertises the pinned profile on voice.prepare and voice.synthesize).
The voice languages are the pinned entry's `languages`, else its operation's.
`voice_language_policy` (in work and snapshot) is `supported` when they include
the book language: every Script v2 utterance in another unadvertised language
gets `read_as` the book language in the effective Script (never in plan output),
its voice binding language becomes the render language, and
`read_as_by_chapter` counts them. It is `unsupported` (voice work withheld,
`missing_languages:[book_language]`) without the book language, and `unverified`
when nothing matching is recorded. Text corrections keep block languages:
replacement text takes the language of the last byte it replaces. Voice
`voice.prepare` work items for a Script v2 carry `required_features`.

##### Window books: version-2 inputs and the voice language policy

A window book (a book that has adopted a Script fragment) plans from the
same inputs as window planning. `adopt_script_fragment` accepts a
`script_fragment` version 2, and a manifest of either version whose inputs
name version-2 segmentation or attribution, because `conductor.plan_window`
advertises `reading.block_language.v1` and `cast.chapter_slice.v1`; the same
tokens among the `conductor.plan` features are about whole Scripts. The
adoption rules are otherwise those of version 1:

- version-2 segmentation and attribution are bound to the accepted reading by
  recomputing the chapter slice, as in planning. The command needs no grant
  for the slice; one that is granted is verified like any other dependency;
- a manifest whose version is not the version of the Script it binds, or
  whose Script version is not the version of its `reading_book`, is
  malformed: `invalid_input`, whatever book it is sent to;
- a version-2 manifest sent to a book whose accepted reading is another one
  (a version-1 reading, for instance) is `conflict`, by the stale-basis rule;
- a chapter's coverage has one plan key, so it never mixes manifest versions.

The version-2 analysis reaches a window book through `accept_artifacts`, from
a host that runs Cast itself. Once a book is a window book, `accept_artifacts`
takes version 2 of what window planning reads and emits: `reading_book`,
`segmentation`, `attribution`, `script` and `script_fragment`. It refuses
every other version-2 artifact, a mention set for one, with `unsupported`. A
new reading or analysis invalidates the coverage it replaces, as for version
1; with slice-bound analysis a reading revision that leaves a chapter
unchanged keeps that chapter's segmentation and attribution valid for the
new plan. A bare Script follows the legacy rules whatever its version: it is
accepted as the whole Script of a chapter that has no windows, in a window
book as in any other, while the whole replacement of a window chapter and
the inner Script of a known manifest stay `unsupported`. Cast analysis
planned by the Conductor (`set_cast_processor`, `adopt_analysis`) and
character identity stay refused in a window book, and a book that holds a
pinned Cast processor, adopted analyses, derived speakers or merged
characters cannot adopt a fragment.

`set_voice_capabilities` is valid in a window book, and before its first
fragment. A window book has the voice language policy by the rules above,
fragment by fragment:

- `head.voice_language_policy` reports it: `unverified` while no matching
  capabilities are recorded, as in a whole-Script book, and again after
  `set_profile` to a profile the recorded capabilities do not advertise. One
  exception keeps what version-1 window books publish: over a version-1
  reading, a window book in which no voice capabilities were recorded
  reports no policy, as before this release;
- under `supported`, each utterance of a version-2 window Script in a language
  the voice does not advertise gets `read_as` the book language in the
  effective Script of its fragment, the Script `page(utterances)` names and
  `voice.prepare` is planned on, and its voice binding takes that render
  language. The manifest and the Script the planner emitted keep their bytes.
  An effective Script may exceed `max_script_bytes`, and the 131072-byte cap,
  by its `read_as` members: the limit is on the planner's output. A whole
  Script version 2 of a chapter without windows gets `read_as` in its
  effective Script as in a whole-Script book;
- `read_as_by_chapter` counts covered utterances only, in chapters with an
  accepted Script or current fragments; such a chapter has an entry, possibly
  0. For a chapter that is not completely covered the count is that of the
  utterances planned so far, and grows with a later adoption;
- under `unsupported` no voice work is planned and `page(work)` is empty.

A text correction in a version-2 window book keeps the block languages of
the projected reading, as in a whole-Script book. `request_work` in a window
book accepts `cast.chapter_slice.v1`, `reading.block_language.v1` and
`conductor.voice_languages.v1` beside the features of 1.1.0, and no other
later feature.

#### Character identity

Character identity is a property of a book (docs/adr/0018). `describe`
advertises `conductor.character_identity.v1`: the token says that this
Conductor can switch a book to the identity rules, not that any book is
switched. A book is switched by one command, and stays switched.

`enable_character_identity` has the payload `{}` and nothing else. It is an
ordinary command: the `expected_revision` guard, one receipt, one event of the
same type. Its result and its event payload are `{changed}`: `true` when this
command switched the book, `false` when the book was already switched. A retry
of the command id that switched the book returns that receipt and records no
event. There is no command to switch a book back.

The command is refused, and nothing changes:

- on a window book (a book that has adopted a Script fragment): `unsupported`,
  whatever its cast. A switched book in turn refuses `adopt_script_fragment`
  with `unsupported`, so no book is both;
- on a book whose accepted cast cannot be converted: `conflict`, naming
  `cast_not_convertible`. That is a cast in which the anchors of one accepted
  character hold those of another (at least half of each one's lines, in the
  chapters both have lines in, are the other's). The command can be sent again
  once the cast no longer has such a pair.

Switching converts the accepted cast in the same command. Each accepted
character becomes a register entry under its own id, with its voice, its
aliases as the host's labels and its anchors, which stay published and are
what recognises it; a character without anchors is recognised only through
its bindings. Each binding of the by-id map becomes the binding of that
candidate of the analysis it was accepted from; a candidate of another
analysis with the same id is that character only when its lines hold the
character's anchors. A line that was heard keeps its speaker, and a character
keeps the voice of its first heard line unless the listener chose one. The
speakers of lines not yet heard, the proposals and what is published are then
recomputed from the rules.

A book that is not switched behaves as under wire 1.1.0 for cast acceptance,
speakers and publication:

- `accept_cast` binds each candidate by its id; none of the identity rules
  refuses or confirms a mapping;
- no speaker id is derived: a Script names only candidates whose id is bound;
- nothing is withheld by the listening horizon: a character shows the anchors
  and aliases `accept_cast` gave it;
- the snapshot and `head` carry no `character_identity`, the snapshot no
  `identity_proposals`, and the stored state nothing of identity;
- an `accept_cast` entry carrying `confirmed_merge`, whatever its value,
  `merge_characters` and `separate_characters` are refused with `unsupported`;
- cast analysis plans one book-wide reconcile (see above).

Such a book keeps the other features of this release: cast analysis by
chapter slice, Script version 2 with `voice_language_policy` and `read_as`,
and the compact stored form.

A switched book carries `character_identity: true` in snapshot version 2 and
in `head`, and `identity_proposals` (possibly empty) in the snapshot. Its
accepted characters are a register the Conductor keeps; cast candidates are
derived and recomputed freely (docs/adr/0006). The rules live in the pure
module `identity` and are applied by `authority::register`:

- A candidate is an accepted character by an explicit listener act, or when its
  anchored lines (mentions resolved to source anchors) overlap the character's:
  within the chapters where both have lines, at least half of each side's lines
  are the other's (`identity::overlap`). Labels and candidate ids never bind:
  explicit bindings are kept per analysis and candidate. A candidate holding two
  characters' lines equally is neither, and the two are proposed.
- A candidate is seen through its lines up to the end of the chapter whose lines
  it speaks. A grouping is known only at its last line: a later analysis may
  join an earlier identity, never move an earlier candidate, so identities do
  not depend on the listening position or on when they were computed.
- A candidate nobody accepted is a derived identity (`lc-…`) that Scripts may
  name, with one voice. It becomes an accepted character, keeping its id, when
  one of its lines is first heard (`record_playback`) or the listener acts on it
  (`set_voice`, a speaker correction, `merge_characters`, `separate_characters`).
  Its published labels and anchors are only what the listener has heard; the
  rest of its lines recognise it without being shown.
- Accepted characters are never merged automatically. Unaccepted candidates of
  two analyses merge only on strong evidence: at least two shared lines and two
  thirds of each side, or the same lines in the chapters both cover.
- Evidence that two identities are one person (overlapping lines, or an equal
  label without overlap) is a proposal, known at the last line of every grouping
  it rests on. Snapshot `identity_proposals` lists, one per pair, those the
  listener has heard past, ranked and capped at five. The horizon is the end of
  the furthest line with heard evidence: it only grows, and seeking moves
  nothing. `merge_characters {logical_character_id, into_logical_character_id}`
  merges (published as a cast_snapshot redirect); `separate_characters
  {logical_character_ids:[a,b]}` says they are two people.
- A speaker known only by descriptions is one identity per chapter, and is never
  asked about across chapters.
- A line keeps the speaker it was heard as, and a character keeps the voice it
  was first heard in, until the listener chooses another with `set_voice`. The
  narrator likewise keeps the voice of the first heard line read in it, and
  unattributed lines are read in the narrator's voice while `unknown` has none
  of its own. In a book that is not switched each line keeps the voice its
  Script suggests unless the listener set its speaker's voice, as under 1.1.0.

Identities are recomputed only when an input changes (a reading or Script is
accepted, or the cast changes), each mention resolved once per pass. A database
written by release 1.1.x opens as it is; its books are not switched.

#### Corrections and listening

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

#### Android and native hosts

`cargo build --target aarch64-linux-android --release` produces
`libwhisperbook_conductor.so` with a configured Android NDK linker. A static
library and normal Rust library are also built. The C header is
[`include/whisperbook_conductor.h`](../include/whisperbook_conductor.h).

`wb_conductor_call(db_path, request_json)` accepts
`{"schema_version":1,"action":"command","store_path":"HOST_LOCAL","command":...}`,
or actions `observe` (`book_id,cursor`), `work` (`book_id`), `describe`,
`execute` (`invocation`, `store_path`), `forget_book` (`book_id`) and
`referenced_digests` (see "Forgetting a book"). The response is `{ok:true,result:...}` or
`{ok:false,error:...}`. Release its owned UTF-8 result exactly once with
`wb_conductor_free`. No Rust object layout crosses JNI/C. The CLI `call` command
uses the same dispatcher.

#### Verification scope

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

##### Implementation release and planner identity

Implementation release 1.0.1 reduces temporary allocations for complete observations. Reading and script DOMs move from the owned loaded state into the snapshot after derived readiness and playback calculations; observation and C response envelopes likewise move their existing values. The full snapshot, events, cursor/reset behavior and public JSON schemas remain unchanged. This patch adds no reader-specific API and changes no command rollback behavior. The pure planner retains its published `adapter_version: "1.0.0"` execution profile, capability metadata and implementation provenance so pinned requests and script artifacts stay compatible.

Implementation release 1.0.2 avoids cloning the loaded book state before applying a command. Accepted state and events are still persisted only after successful validation; rejected receipts retain the original revision and cursor and leave the database row untouched. Artifact closure verification reads each JSON dependency once through the same grant, byte/hash, envelope and canonical JSON checks, followed by the same full dependency traversal. This introduces no shared book cache or validation shortcut. Planner execution profiles, provenance and artifact identities remain at the published 1.0.0 identity.

Implementation release 1.0.3 reuses verified immutable anchor inputs only within one `accept_cast` command. Full ArtifactRef keys retain schema/media/length distinctions; first-match ID and source-map indexes preserve original evidence order, duplicate behavior and errors. All source-map, UTF-8, quote, context and original-source checks remain in place for every anchor. A 128 MiB serialized-input and index budget evicts oldest entries or bypasses oversized entries without rejecting otherwise valid inputs; caller-owned immutable data stays valid after eviction. Cached data is discarded when the command returns, and subsequent commands verify bytes again. No anchors or evidence are dropped, and the published planner execution identity remains 1.0.0.

Implementation release 1.2.0 adds cast analysis by chapter slice, per-utterance language, character identity and the listening horizon (proposed wire 1.2.0, see above) on top of 1.1.6: the Script windows release 1.1.0, the bounded window reads and planning locator of 1.1.1, the shared verified graph of 1.1.2, the utterance anchor of 1.1.3, the finish-current signal for a pinned excluded take of 1.1.4, and the reused decoding and command-local voice inputs of 1.1.5. Character identity applies to a book only after `enable_character_identity` switched it; a book that is not switched accepts its cast by candidate id as release 1.1.x does and stores nothing of identity. In release 1.2.0 these features applied to whole-Script books only: a window book kept the rules of 1.1.0, refused the commands and version-2 artifacts of these features and the switch to character identity, planned no cast analysis and derived no identities, and a book that already used them, or was switched, could not adopt a Script fragment. Release 1.3.0 (below) brings the version-2 planning inputs and the voice language policy to window books; the rest stands. The pure planner keeps its published execution identity `1.0.0`; the new behaviour is selected by required features, not by that version. The check that accepted artefacts only grow keeps a copy of the earlier reference list alone, so a command still applies without cloning the loaded reading. Cast acceptance and the identity passes resolve evidence through the verified inputs of 1.0.3, one cache per pass, so an input that many evidence entries cite is read and verified once per pass. The verified graph of `accept_artifacts` (1.1.2) is separate from those inputs: it checks the command's grants and keeps no dependency bytes, so an identity pass that follows in the same command reads its inputs again, as it did before. The releases 1.1.3 to 1.1.5 apply to every book, switched or not, with or without windows: `page(utterances)` takes the utterance anchor, the snapshot and `head` report `finish_current_utterance` for a pinned excluded take, decoded JSON is reused process-wide after the fresh byte checks, and voice metadata and bindings are resolved once per command through the voice inputs of 1.1.5, which replace the per-pass binding cache this release had; the render language of a version-2 Script line is still derived from that binding for each line. `conductor.plan` keeps the full-closure checks of 1.1.2 for every reference a request grants, and still accepts a request that grants its payload references alone.

Implementation release 1.3.0 lets window planning take the inputs of `conductor.plan` and gives window books the voice language policy (contract 0b9c5a9, proposed wire 1.2.0; see "Window books: version-2 inputs and the voice language policy"). `conductor.plan_window`, still operation version 1, accepts version-2 segmentation and attribution under `cast.chapter_slice.v1` and a version-2 reading_book under `reading.block_language.v1`, cuts its windows from the `conductor.plan` sequence of those inputs, and emits a Script and a `script_fragment` in the version of the reading; it advertises both tokens, version 2 of those inputs and versions 1 and 2 of its two outputs. A request whose required features disagree with its references is `invalid_input`: until this release a version-2 input was answered `unsupported`. `adopt_script_fragment` accepts the resulting manifests; `accept_artifacts` in a window book takes version 2 of the three planning inputs, of a bare Script for a chapter without windows and of a manifest; `set_voice_capabilities` is valid in a window book, and neither recorded voice capabilities nor a whole Script version 2 prevents a book from adopting its first fragment any longer; `read_as` is set in the effective Script of each fragment; `head` reports the policy; and `page(work)` is empty under an `unsupported` policy. Nothing changes for version-1 windows or for books without windows: plan keys, manifests, Scripts, `head` and `page` bytes are those of 1.2.0, and a window book over a version-1 reading without recorded voice capabilities reports no policy. Conductor-planned cast analysis and character identity remain unavailable in window books. The pure planner keeps its published execution identity `1.0.0`.

Implementation release 1.4.0 publishes the end of a story in the bounded head (`playback_ended`, contract proposal 1.2.0, `docs/script-windows.md`). Nothing else changes: no command, no stored state, no snapshot byte and no head byte of a book that is not at its end. What playback goes on to when it holds no line is now decided by one read-only function, which resuming playback and the head both use, so the two cannot disagree. The planner's execution identity stays 1.0.0.

Implementation release 1.4.6 lets a host delete a book for good (`conductor.forget_book.v1`, see "Forgetting a book"): `forget_book` removes one book's rows from the four tables, and `referenced_digests` names what the remaining rows still need. Nothing else changes: no command, no stored state, no snapshot, head, page or receipt byte. 1.4.5 is a separate release line (version 2 of `cast_candidates` and `voice_library`); this one is built on 1.4.4. The planner's execution identity stays 1.0.0.

Implementation release 1.4.7 is 1.4.6 with the change of 1.4.5: `artifact::schema_versions` accepts versions 1 and 2 of `cast_candidates` and `voice_library` (a gender per candidate and per voice, `cast.candidate_gender.v1`, contracts `feature/gendered-voices`). The Conductor stores and binds them and reads no gender; a window book takes a version-2 cast proposal through `accept_artifacts`, and version 2 of cast analysis is still refused there. Forgetting a book is unchanged. The planner's execution identity stays 1.0.0.

Implementation release 1.4.8 accepts a model file of the pinned voice profile that the phone does not hold (`conductor.unheld_model_assets.v1`, advertised on `conductor.plan`): Voice may run on a server, so a take's render request names `whisperbook.model_asset` files the phone never had. A reference is accepted without being read when it is a granted `whisperbook.model_asset`, is among the `model_assets` of the book's pinned profile, and its object file is absent; it is then taken on its pinned digest and length. A file that is present is read and checked exactly as before, and any other absent file is still refused as before (`unavailable`; an absent pinned model that is not granted gets the grant error). The rule is one function (`Store::unheld_pinned_model`) used by `accept_artifacts`, `adopt_take` and window fragments, and an accepted absent file counts as recorded, so its parents are still verified once per process. Nothing else changes: no command, no stored state, no snapshot, head, page or receipt byte. The planner's execution identity stays 1.0.0.
