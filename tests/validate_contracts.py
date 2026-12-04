#!/usr/bin/env python3
"""Validate real `whisperbook-conductor` v2.0.0 CLI outputs against Contracts v2.0 JSON Schemas."""

import hashlib
import json
import subprocess
import tempfile
from pathlib import Path

from jsonschema import Draft202012Validator
from referencing import Registry, Resource

ROOT = Path(__file__).resolve().parents[2]
SCHEMAS_DIR = ROOT / "whisperbook-contracts" / "schemas"
BIN = ROOT / "whisperbook-conductor" / "target" / "release" / "whisperbook-conductor"
if not BIN.exists():
    BIN = ROOT / "whisperbook-conductor" / "target" / "debug" / "whisperbook-conductor"


def load_registry() -> Registry:
    resources = []
    for path in SCHEMAS_DIR.rglob("*.json"):
        data = json.loads(path.read_text(encoding="utf-8"))
        if "$id" in data:
            resources.append((data["$id"], Resource.from_contents(data)))
    return Registry().with_resources(resources)


REGISTRY = load_registry()


def validate(schema_rel: str, instance) -> None:
    schema = json.loads((SCHEMAS_DIR / schema_rel).read_text(encoding="utf-8"))
    validator = Draft202012Validator(schema, registry=REGISTRY)
    errors = sorted(validator.iter_errors(instance), key=lambda e: list(e.path))
    if errors:
        msg = "\n".join(f"  - {list(e.path)}: {e.message}" for e in errors[:10])
        raise AssertionError(f"Schema validation failed for {schema_rel}:\n{msg}")


def canonical_bytes(obj) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def write_cas_bytes(store_dir: Path, schema_id: str, media_type: str, raw: bytes) -> dict:
    sha = hashlib.sha256(raw).hexdigest()
    objects = store_dir / "objects"
    objects.mkdir(parents=True, exist_ok=True)
    (objects / sha).write_bytes(raw)
    return {
        "schema_id": schema_id,
        "schema_version": 2,
        "sha256": sha,
        "media_type": media_type,
        "byte_length": len(raw),
    }


def write_cas_json(store_dir: Path, obj: dict) -> dict:
    return write_cas_bytes(store_dir, obj["schema_id"], "application/json", canonical_bytes(obj))


def read_cas_json(store_dir: Path, ref: dict) -> dict:
    return json.loads((store_dir / "objects" / ref["sha256"]).read_text(encoding="utf-8"))


def run_cli(args: list[str], stdin_obj=None) -> str:
    stdin_text = None if stdin_obj is None else json.dumps(stdin_obj)
    proc = subprocess.run(
        [str(BIN), *args],
        input=stdin_text,
        text=True,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"CLI failed ({proc.returncode}) for {args}:\nSTDOUT: {proc.stdout}\nSTDERR: {proc.stderr}"
        )
    return proc.stdout


def main() -> None:
    assert BIN.exists(), f"Binary not found at {BIN}"
    # 1. describe
    caps = json.loads(run_cli(["describe"]))
    validate("capabilities.schema.json", caps)
    print("[PASS] describe -> capabilities.schema.json")

    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        store_dir = tmp_path / "store"
        db_path = tmp_path / "conductor.db"

        # 2. execute conductor.plan_window
        text = "Hello world. Second sentence."
        src_bytes = write_cas_bytes(store_dir, "whisperbook.source_bytes", "text/plain", text.encode("utf-8"))
        snap_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.source_snapshot",
                "schema_version": 2,
                "media_type": "text/plain",
                "source_name": "a.txt",
                "language": "en",
                "content": src_bytes,
            },
        )
        raw_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.raw_book",
                "schema_version": 2,
                "source_snapshot": snap_ref,
                "source_text": src_bytes,
                "title": "Schema Book",
                "language": "en",
                "chapters": [],
                "blocks": [],
            },
        )
        slice_ref = write_cas_json(store_dir, {"schema_id": "whisperbook.chapter_slice", "schema_version": 2})
        vl_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.voice_library",
                "schema_version": 2,
                "voices": [
                    {
                        "voice_id": "v-n",
                        "engine_id": "kokoro",
                        "preset_id": "v-n",
                        "language": "en",
                        "license": "Apache-2.0",
                        "model_assets": [],
                        "gender": "unknown",
                    }
                ],
            },
        )
        cast_cands_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.cast_candidates",
                "schema_version": 2,
                "mention_sets": [],
                "candidates": [],
                "base_cast": None,
                "storyteller_gender": "unknown",
            },
        )
        reading_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.reading_book",
                "schema_version": 2,
                "raw_book": raw_ref,
                "title": "Schema Book",
                "language": "en",
                "coverage": {"status": "complete"},
                "source_map": [],
                "chapters": [{"chapter_id": "ch1", "title": "One", "block_ids": ["b0"]}],
                "blocks": [
                    {
                        "block_id": "b0",
                        "role": "narration",
                        "text": text,
                        "source_ranges": [{"start": 0, "end": len(text)}],
                    }
                ],
            },
        )
        seg_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.segmentation",
                "schema_version": 2,
                "chapter_slice": slice_ref,
                "chapter_id": "ch1",
                "spans": [
                    {"span_id": "s0", "block_id": "b0", "range": {"start": 0, "end": 12}, "kind": "narration"},
                    {"span_id": "s1", "block_id": "b0", "range": {"start": 13, "end": len(text)}, "kind": "narration"},
                ],
            },
        )
        attr_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.attribution",
                "schema_version": 2,
                "chapter_slice": slice_ref,
                "segmentation": seg_ref,
                "cast_candidates": cast_cands_ref,
                "decisions": [
                    {"span_id": "s0", "speaker_kind": "narrator", "confidence": 1},
                    {"span_id": "s1", "speaker_kind": "narrator", "confidence": 1},
                ],
            },
        )
        va_ref = write_cas_json(
            store_dir,
            {
                "schema_id": "whisperbook.voice_assignment",
                "schema_version": 2,
                "cast_candidates": cast_cands_ref,
                "voice_library": vl_ref,
                "narrator_voice_id": "v-n",
                "assignments": [],
            },
        )
        inv = {
            "execution_id": "exec-schema",
            "attempt_id": "att-1",
            "request": {
                "operation_id": "conductor.plan_window",
                "operation_version": 2,
                "payload": {
                    "reading_book": reading_ref,
                    "segmentation": seg_ref,
                    "attribution": attr_ref,
                    "voice_assignment": va_ref,
                    "start_ordinal": 0,
                    "max_utterances": 8,
                    "max_script_bytes": 65536,
                },
                "input_artifacts": [reading_ref, seg_ref, attr_ref, va_ref],
                "required_features": [],
                "execution_profile": {
                    "profile_id": "conductor-v2",
                    "adapter_id": "whisperbook-conductor",
                    "adapter_version": "2.0.0",
                    "model_assets": [],
                    "semantic_settings": {},
                },
            },
        }
        validate("invocation.schema.json", inv)
        raw_events = run_cli(["execute", "--store", str(store_dir)], stdin_obj=inv)
        events = [json.loads(line) for line in raw_events.strip().splitlines()]
        for ev in events:
            validate("event.schema.json", ev)
        assert events[-1]["type"] == "completed"
        outputs = events[-1]["result"]["output_refs"]
        validate("artifacts/script.schema.json", read_cas_json(store_dir, outputs[0]))
        validate("artifacts/script_fragment.schema.json", read_cas_json(store_dir, outputs[1]))
        print("[PASS] execute conductor.plan_window -> event, script, script_fragment schemas")

        # 3. Local call actions against conductor-local-call & conductor-local-response schemas
        def local_call(req: dict) -> dict:
            validate("conductor-local-call.schema.json", req)
            resp = json.loads(run_cli(["call", "--db", str(db_path)], stdin_obj=req))
            validate("conductor-local-response.schema.json", resp)
            assert resp["ok"] is True, f"Expected ok=True, got {resp}"
            return resp["result"]

        profile = {
            "profile_id": "voice-default",
            "adapter_id": "whisperbook-voice",
            "adapter_version": "2.0.0",
            "model_assets": [],
            "semantic_settings": {"engine": "kokoro", "encoding": "opus"},
        }
        r = local_call(
            {
                "schema_version": 2,
                "action": "command",
                "store_path": str(store_dir),
                "command": {
                    "command_id": "c1",
                    "book_id": "schema-book",
                    "expected_revision": 0,
                    "type": "open_book",
                    "payload": {
                        "source_snapshot": snap_ref,
                        "profile": profile,
                        "input_artifacts": [snap_ref, src_bytes],
                    },
                },
            }
        )
        rev = r["revision"]

        r = local_call(
            {
                "schema_version": 2,
                "action": "command",
                "store_path": str(store_dir),
                "command": {
                    "command_id": "c2",
                    "book_id": "schema-book",
                    "expected_revision": rev,
                    "type": "accept_artifacts",
                    "payload": {
                        "artifacts": [reading_ref],
                        "input_artifacts": [reading_ref, raw_ref, snap_ref, src_bytes],
                    },
                },
            }
        )
        rev = r["revision"]

        r = local_call(
            {
                "schema_version": 2,
                "action": "command",
                "store_path": str(store_dir),
                "command": {
                    "command_id": "c3",
                    "book_id": "schema-book",
                    "expected_revision": rev,
                    "type": "adopt_script_fragment",
                    "payload": {
                        "fragment": outputs[1],
                        "input_artifacts": [outputs[1], outputs[0], reading_ref, raw_ref, snap_ref, src_bytes, seg_ref, slice_ref, attr_ref, cast_cands_ref, va_ref, vl_ref],
                    },
                },
            }
        )
        rev = r["revision"]

        r = local_call(
            {
                "schema_version": 2,
                "action": "command",
                "store_path": str(store_dir),
                "command": {
                    "command_id": "c4",
                    "book_id": "schema-book",
                    "expected_revision": rev,
                    "type": "add_bookmark",
                    "payload": {
                        "bookmark": {
                            "bookmark_id": "bm1",
                            "anchor": {
                                "source_snapshot": snap_ref,
                                "range": {"start": 0, "end": 5},
                                "quote": "Hello",
                                "prefix": "",
                                "suffix": " world.",
                            },
                            "note": "Start",
                            "created_at": "2026-12-04T19:00:00Z",
                        }
                    },
                },
            }
        )
        rev = r["revision"]

        obs = local_call(
            {
                "schema_version": 2,
                "action": "observe",
                "store_path": str(store_dir),
                "book_id": "schema-book",
                "cursor": 0,
            }
        )
        validate("conductor-observation.schema.json", obs)
        validate("conductor-snapshot.schema.json", obs["snapshot"])
        validate("artifacts/cast_snapshot.schema.json", obs["snapshot"]["cast_snapshot"])
        print("[PASS] observe -> conductor-observation, conductor-snapshot, cast_snapshot schemas")

        work = local_call(
            {
                "schema_version": 2,
                "action": "work",
                "store_path": str(store_dir),
                "book_id": "schema-book",
            }
        )
        validate("conductor-work.schema.json", work)
        print("[PASS] work -> conductor-work.schema.json")

        head = local_call(
            {
                "schema_version": 2,
                "action": "head",
                "store_path": str(store_dir),
                "book_id": "schema-book",
                "snapshot_versions": [2],
                "max_bytes": 65536,
            }
        )
        validate("conductor-window-reader.schema.json", head)
        page = local_call(
            {
                "schema_version": 2,
                "action": "page",
                "store_path": str(store_dir),
                "book_id": "schema-book",
                "revision": rev,
                "collection": "bookmarks",
                "max_items": 16,
                "max_bytes": 16384,
            }
        )
        validate("conductor-window-reader.schema.json", page)
        print("[PASS] head + page(bookmarks) -> conductor-window-reader.schema.json")

        compact = local_call(
            {
                "schema_version": 2,
                "action": "compact_book",
                "store_path": str(store_dir),
                "book_id": "schema-book",
                "retain_undo_takes": 2,
            }
        )
        assert compact["book_id"] == "schema-book"
        print("[PASS] compact_book -> conductor-local-response.schema.json")

        refs = local_call(
            {
                "schema_version": 2,
                "action": "referenced_digests",
                "store_path": str(store_dir),
            }
        )
        assert len(refs["sha256"]) > 0

        forgotten = local_call(
            {
                "schema_version": 2,
                "action": "forget_book",
                "store_path": str(store_dir),
                "book_id": "schema-book",
            }
        )
        assert forgotten["forgotten"] is True
        print("[PASS] referenced_digests + forget_book -> conductor-local-response.schema.json")

    print("ALL CONDUCTOR v2.0.0 CONTRACT SCHEMA CHECKS PASSED!")


if __name__ == "__main__":
    main()
