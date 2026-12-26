from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from scripts.check_public_hygiene import expanded, split_local_rules

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/check_public_hygiene.py"


def block(kind: int, body: bytes, *, last: bool) -> bytes:
    return bytes([kind | (0x80 if last else 0)]) + len(body).to_bytes(3, "big") + body


class PublicHygieneExpansionTests(unittest.TestCase):
    def test_flac_scan_keeps_every_metadata_block_and_drops_audio_frames(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            metadata = b"fLaC" + block(0, bytes(34), last=False) + block(4, b"TITLE=private", last=True)
            path = Path(tmp) / "clip.flac"
            path.write_bytes(metadata + b"\xff\xf8 audio frames")
            self.assertEqual(expanded(path), metadata)

    def test_flac_without_a_final_metadata_block_is_scanned_whole(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = b"fLaC" + block(0, bytes(34), last=False) + b"rest"
            path = Path(tmp) / "broken.flac"
            path.write_bytes(raw)
            self.assertEqual(expanded(path), raw)

    def test_ctc_scan_keeps_json_header_and_drops_float_matrix(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            header = b'{"frames":2,"labels":["-","a"]}\n'
            path = Path(tmp) / "emissions.ctc"
            path.write_bytes(header + b"\x00" * (2 * 2 * 4))
            self.assertEqual(expanded(path), header)

    def test_ctc_with_mismatched_body_size_is_scanned_whole(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = b'{"frames":2,"labels":["-","a"]}\nshort'
            path = Path(tmp) / "broken.ctc"
            path.write_bytes(raw)
            self.assertEqual(expanded(path), raw)

    def test_require_local_rules_forbidden_paths_and_git_history(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = {
                key: val for key, val in os.environ.items()
                if not key.startswith("GIT_")
            }
            env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
            subprocess.check_call(["git", "init", "-q", "-b", "main"], cwd=root, env=env)
            subprocess.check_call(["git", "config", "user.name", "demo"], cwd=root, env=env)
            subprocess.check_call(["git", "config", "user.email", "demo@example.invalid"], cwd=root, env=env)
            (root / "scripts").mkdir()
            (root / "scripts/check_public_hygiene.py").write_bytes(SCRIPT.read_bytes())
            (root / "notes.txt").write_text("host.t" + "s.net\n", encoding="utf-8")
            subprocess.check_call(["git", "add", "-A"], cwd=root, env=env)
            subprocess.check_call(["git", "commit", "-qm", "initial"], cwd=root, env=env)
            (root / "notes.txt").write_text("clean\n", encoding="utf-8")
            subprocess.check_call(["git", "commit", "-qam", "clean"], cwd=root, env=env)

            req_missing = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py", "--require-local-rules"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(req_missing.returncode, 1)

            hist = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py", "--git-history"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(hist.returncode, 1)
            self.assertIn("private host", hist.stdout)

            (root / (".en" + "v")).write_text("OK=1\n", encoding="utf-8")
            bad_path = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(bad_path.returncode, 1)
            self.assertIn("forbidden file", bad_path.stdout)

    def test_split_local_rules_accepts_flat_structured_and_hybrid_formats(self) -> None:
        self.assertEqual(
            split_local_rules({"a": "pat_a"}),
            ({"a": "pat_a"}, {}),
        )
        self.assertEqual(
            split_local_rules({
                "history_rules": {"h": "pat_h"},
                "working_tree_rules": {"w": "pat_w"},
            }),
            ({"h": "pat_h"}, {"w": "pat_w"}),
        )
        self.assertEqual(
            split_local_rules({
                "legacy": "pat_l",
                "working_tree_rules": {"w": "pat_w"},
            }),
            ({"legacy": "pat_l"}, {"w": "pat_w"}),
        )
        with self.assertRaises(ValueError):
            split_local_rules({"working_tree_rules": ["not", "a", "dict"]})

    def test_working_tree_rules_apply_only_to_working_tree_and_skip_git_history(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = {
                key: val for key, val in os.environ.items()
                if not key.startswith("GIT_")
            }
            env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
            subprocess.check_call(["git", "init", "-q", "-b", "main"], cwd=root, env=env)
            subprocess.check_call(["git", "config", "user.name", "demo"], cwd=root, env=env)
            subprocess.check_call(["git", "config", "user.email", "demo@example.invalid"], cwd=root, env=env)
            (root / "scripts").mkdir()
            (root / "scripts/check_public_hygiene.py").write_bytes(SCRIPT.read_bytes())

            (root / "notes.txt").write_text("legacy-tree-only-marker\n", encoding="utf-8")
            subprocess.check_call(["git", "add", "-A"], cwd=root, env=env)
            subprocess.check_call(["git", "commit", "-qm", "commit with retired marker"], cwd=root, env=env)

            (root / "notes.txt").write_text("clean\n", encoding="utf-8")
            subprocess.check_call(["git", "commit", "-qam", "remove retired marker"], cwd=root, env=env)

            rules_path = root / ".git/info/public-hygiene.json"
            rules_path.write_text(
                json.dumps({
                    "history_rules": {"history secret": "forbidden-history-marker"},
                    "working_tree_rules": {"tree only": "legacy-tree-only-marker"},
                }),
                encoding="utf-8",
            )

            clean_run = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py", "--require-local-rules", "--git-history"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(clean_run.returncode, 0, clean_run.stdout + clean_run.stderr)

            (root / "notes.txt").write_text("legacy-tree-only-marker\n", encoding="utf-8")
            dirty_tree = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py", "--require-local-rules", "--git-history"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(dirty_tree.returncode, 1)
            self.assertIn("tree only", dirty_tree.stdout)
            self.assertNotIn("git:", dirty_tree.stdout)

            (root / "notes.txt").write_text("forbidden-history-marker\n", encoding="utf-8")
            subprocess.check_call(["git", "commit", "-qam", "leak history marker"], cwd=root, env=env)
            (root / "notes.txt").write_text("clean\n", encoding="utf-8")
            subprocess.check_call(["git", "commit", "-qam", "clean history marker"], cwd=root, env=env)

            history_hit = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py", "--require-local-rules", "--git-history"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(history_hit.returncode, 1)
            self.assertIn("history secret", history_hit.stdout)
            self.assertIn("git:", history_hit.stdout)

            rules_path.write_text(
                json.dumps({
                    "legacy_flat": "never-matched-token",
                    "working_tree_rules": {"tree only": "legacy-tree-only-marker"},
                }),
                encoding="utf-8",
            )
            hybrid_clean = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py", "--require-local-rules", "--git-history"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(hybrid_clean.returncode, 0, hybrid_clean.stdout + hybrid_clean.stderr)

            rules_path.write_text(
                json.dumps({"history_rules": {}, "working_tree_rules": {}}),
                encoding="utf-8",
            )
            empty_structured = subprocess.run(
                [sys.executable, "scripts/check_public_hygiene.py", "--require-local-rules"],
                cwd=root, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(empty_structured.returncode, 1)
