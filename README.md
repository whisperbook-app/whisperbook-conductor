# Whisperbook Conductor

Independent Rust book authority and pure semantic script planner (version 1.5.1, Whisperbook wire v1.1.0 with opt-in v1.2.0 Script windows). It does not depend on any processor implementation, shared runtime, inference model or worker database.

**About.** This is a personal, experimental project, built with substantial help from AI coding agents (Claude Code and Codex); commits made with Claude Code carry `Co-Authored-By` trailers. Where the docs mention "the owner", they mean the maintainer.

```mermaid
flowchart LR
  Host["Host app / Companion"] -->|"CLI or C call (wb_conductor_call)"| C["Conductor"]
  C --> P["Pure planner: conductor.plan, conductor.plan_window"]
  C --> A["Book authority: command, observe, work, head, page, forget_book"]
  A --> DB[("SQLite: books, book_readings, book_events, receipts (WAL, FULL sync)")]
  A --> S[("Artifact store: STORE/objects/SHA256, RFC 8785 JSON")]
  P -->|"NDJSON events: Script, script_fragment"| Host
  A -->|"work items: cast analysis, voice.prepare, voice.synthesize"| Host
```

Host flow for one book (each step is a durable, idempotent command with a receipt):

```mermaid
sequenceDiagram
  participant H as Host
  participant C as Conductor
  H->>C: open_book (source_snapshot, pinned Voice profile, grants)
  H->>C: accept_artifacts (reading_book, proposals)
  H->>C: accept_cast (optional)
  H->>C: accept script, or adopt_script_fragment per window
  H->>C: work
  C-->>H: voice.prepare
  H->>C: accept render_request
  C-->>H: voice.synthesize
  H->>C: adopt_take (take, timing, quality)
  H->>C: set_playback / record_playback
  H->>C: forget_book (optional, deletes the book's rows)
```

## Build, run, test

| Task | Command |
|---|---|
| Test | `cargo test --locked` |
| Build | `cargo build --release --locked` |
| Capabilities | `target/release/whisperbook-conductor describe` |
| Plan | `target/release/whisperbook-conductor --store ./artifacts execute < invocation.json` |
| Command | `target/release/whisperbook-conductor --db ./books.db --store ./artifacts command < command.json` |
| Observe / work | `target/release/whisperbook-conductor --db ./books.db observe book-1 0` / `... work book-1` |
| Android | `cargo build --target aarch64-linux-android --release` (`libwhisperbook_conductor.so`) |

C header: [include/whisperbook_conductor.h](include/whisperbook_conductor.h). `wb_conductor_call` actions: `command`, `observe`, `work`, `describe`, `execute`, `forget_book`, `referenced_digests`. Contract fixtures are copied under [tests/fixtures](tests/fixtures); no other Whisperbook checkout is needed.

## Recent releases

| Release | Change | Measured (source in brackets) |
|---|---|---|
| 1.4.1 | Non-root JSON artifacts checked from bytes, never decoded into a DOM | `tests/verification_memory.rs` bounds closure check to the largest artifact |
| 1.4.2 | Stored state keeps the reading's reference, not the reading | `set_playback` on 3.3 MB reading, debug: 47 MB / 189 ms -> 10 KB / 0.3 ms [`tests/book_state_memory.rs`, synthetic reading] |
| 1.4.4 | Unchanged artifact verified once per process (`lstat` identity) | 20 commands on 51 MB + 51 MB closure, release laptop: 4,055 ms -> 464 / 478 ms; not yet measured on a device [manual run of the ignored `tests/verify_once_timing.rs`, synthetic closure] |
| 1.4.6 | `forget_book` deletes one book's rows; `referenced_digests` lists what remaining rows name | no command, state, snapshot, head, page or receipt byte changes |
| 1.4.7 | Accepts version 2 of `cast_candidates` and `voice_library` (genders, stored but not read) | |
| 1.4.8 | Pinned model files the phone does not hold are accepted on their pinned digest and length | |
| 1.5.0 | Under `conductor.passages.v1`, one speaker's consecutive sentences in a paragraph are planned as one utterance, up to 400 bytes; plan key semantics v2. Without it, planning is unchanged | Ch. 2–7 of the owner's book: 4,556 utterances -> 2,631 (Cast 1.8.0) [manual measurement on a private, copyrighted book; not reproducible from this repository] |

The planner keeps execution identity 1.0.0. Device latency, speech quality and peak Android memory need separate host acceptance.

License: MIT ([LICENSE](LICENSE)).

History and detailed notes: [docs/journal.md](docs/journal.md)
