<img src="docs/assets/repository-icon.png" width="112" height="112" alt="" align="right">

# Whisperbook Conductor

Conductor owns the accepted state of a Whisperbook book. It records cast decisions and corrections, plans the ordered narration script, and adopts verified audio takes. Hosts run the work Conductor returns, then bring the results back as artifacts.

## From a prepared book to an adopted take

![Conductor workflow from opening a book and accepting decisions through script planning, audio work, take adoption and playback state.](docs/assets/workflow.webp)

<details>
<summary>Workflow in text</summary>

1. **Open the book.** The host submits the reading and proposals.
2. **Accept decisions.** Record identities, corrections and voice choices.
3. **Plan a script.** Order narration across a script or script window.
4. **Return Voice work.** The host prepares and synthesizes the utterances.
5. **Adopt verified takes.** Check artifacts and accept the audio and timing.
6. **Record playback.** Persist listening position with the book state.

</details>

The semantic planner derives scripts from accepted inputs. The book authority persists commands, receipts and events in SQLite and reads immutable, SHA-256-addressed artifacts. The host can query work, observe changes and forget a book.

## Build and run

| Task | Command |
|---|---|
| Unit and integration tests | `cargo test --locked` |
| Build the CLI and libraries | `cargo build --release --locked` |
| Inspect capabilities | `target/release/whisperbook-conductor describe` |
| Run a planning invocation | `target/release/whisperbook-conductor --store ./artifacts execute < invocation.json` |
| Submit a book command | `target/release/whisperbook-conductor --db ./books.db --store ./artifacts command < command.json` |

Native hosts use [the C header](include/whisperbook_conductor.h). The [Conductor API](https://github.com/whisperbook-app/whisperbook-contracts/blob/main/docs/conductor-api.md) specifies commands, observations, receipts and work. [Test fixtures](tests/fixtures/) are included in this repository.

Conductor is part of the experimental Whisperbook project, built with help from Claude Code and Codex. Source is [MIT licensed](LICENSE). The [journal](docs/journal.md) records feature flags, releases and scoped measurements.
