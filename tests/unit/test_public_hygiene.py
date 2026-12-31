from __future__ import annotations

import gzip
import json
import unittest

from scripts.check_public_hygiene import expanded_bytes
from support import RepoTestCase


def block(kind: int, body: bytes, *, last: bool) -> bytes:
    return bytes([kind | (0x80 if last else 0)]) + len(body).to_bytes(3, "big") + body


class ExpansionTests(unittest.TestCase):
    def test_flac_scan_keeps_every_metadata_block_and_drops_audio_frames(self) -> None:
        metadata = b"fLaC" + block(0, bytes(34), last=False) + block(4, b"TITLE=private", last=True)
        self.assertEqual(expanded_bytes("clip.flac", metadata + b"\xff\xf8 audio frames"), metadata)

    def test_flac_without_a_final_metadata_block_is_scanned_whole(self) -> None:
        raw = b"fLaC" + block(0, bytes(34), last=False) + b"rest"
        self.assertEqual(expanded_bytes("broken.flac", raw), raw)

    def test_ctc_scan_keeps_json_header_and_drops_float_matrix(self) -> None:
        header = b'{"frames":2,"labels":["-","a"]}\n'
        self.assertEqual(expanded_bytes("emissions.ctc", header + b"\x00" * (2 * 2 * 4)), header)

    def test_ctc_with_mismatched_body_size_is_scanned_whole(self) -> None:
        raw = b'{"frames":2,"labels":["-","a"]}\nshort'
        self.assertEqual(expanded_bytes("broken.ctc", raw), raw)


class ScanTests(RepoTestCase):
    def commit_notes(self, text: str) -> None:
        self.repo.write("notes.txt", text)
        self.repo.commit()

    def local_rules(self, rules: object) -> None:
        self.repo.write(".git/info/public-hygiene.json", json.dumps(rules))

    def scan(self, *args: str, expected: int) -> str:
        return self.verify(self.repo.hygiene(*args), expected)

    def test_history_scans_added_lines_that_look_like_patch_headers(self) -> None:
        token = "ghp_" + "a" * 36
        self.commit_notes("++ " + token + "\n")
        self.repo.git("rm", "notes.txt")
        self.repo.commit()
        output = self.scan("--git-history", expected=1)
        self.assertIn("diff: credential", output)
        self.assertNotIn(token, output)

    def test_history_checks_unquoted_paths_and_expands_archives(self) -> None:
        self.repo.write("日本.pem", "fixture")
        self.repo.write("日本.gz", gzip.compress(b"ghp_" + b"a" * 36))
        self.repo.commit()
        self.repo.git("rm", "日本.pem", "日本.gz")
        self.repo.commit()
        output = self.scan("--git-history", expected=1)
        self.assertIn("日本.pem: forbidden file", output)
        self.assertIn("日本.gz: credential", output)

    def test_history_expands_archives_introduced_only_in_a_merge(self) -> None:
        self.repo.write("retired.gz", gzip.compress(b"clean"))
        self.repo.commit()
        self.repo.git("checkout", "-qb", "side")
        self.repo.write("side.txt", "side")
        self.repo.commit()
        self.repo.git("checkout", "-q", "main")
        self.commit_notes("main")
        self.repo.git("merge", "--no-ff", "--no-commit", "side")
        self.repo.git("rm", "retired.gz")
        self.repo.write("merged.gz", gzip.compress(b"ghp_" + b"a" * 36))
        self.repo.commit()
        self.repo.git("rm", "merged.gz")
        self.repo.commit()
        output = self.scan("--git-history", expected=1)
        self.assertIn("merged.gz: credential", output)
        self.assertIn("1 findings", output)

    def test_untracked_content_is_checked_without_echoing_tokens(self) -> None:
        self.repo.commit()
        token = "ghp_" + "a" * 36
        self.repo.write("notes.txt", "\n".join([token, "secret-codename", "/Use" + "rs/demo/file"]))
        self.local_rules({"codename": "secret-codename"})
        output = self.scan(expected=1)
        self.assertIn("1 local rules, 3 findings", output)
        self.assertNotIn("secret-codename", output)
        self.assertNotIn(token, output)

    def test_private_artifacts_are_found_in_plain_and_gzip_contents(self) -> None:
        self.repo.commit()
        private = "\n".join(["/Volu" + "mes/disk/take", "Drop" + "box", "__CLA" + "UDE", "mix.log" + "icx"])
        self.repo.write("notes.txt", private)
        self.repo.write("packed.bin", gzip.compress(private.encode()))
        output = self.scan(expected=1)
        self.assertIn("8 findings", output)
        self.assertIn("packed.bin", output)

    def test_missing_local_rules_forbidden_paths_and_git_history_are_reported(self) -> None:
        self.commit_notes("host.t" + "s.net\n")
        self.commit_notes("clean\n")

        self.scan("--require-local-rules", expected=1)
        self.assertIn("private host", self.scan("--git-history", expected=1))

        self.repo.write(".en" + "v", "OK=1\n")
        self.assertIn("forbidden file", self.scan(expected=1))

    def test_working_tree_rules_skip_git_history_and_other_rules_reach_it(self) -> None:
        full = ("--require-local-rules", "--git-history")
        tree_only = {"tree only": "legacy-tree-only-marker"}
        self.commit_notes("legacy-tree-only-marker\n")
        self.commit_notes("clean\n")
        self.local_rules({
            "history_rules": {"history secret": "forbidden-history-marker"},
            "working_tree_rules": tree_only,
        })
        self.scan(*full, expected=0)

        self.repo.write("notes.txt", "legacy-tree-only-marker\n")
        output = self.scan(*full, expected=1)
        self.assertIn("tree only", output)
        self.assertNotIn("git:", output)

        self.commit_notes("forbidden-history-marker\n")
        self.commit_notes("clean\n")
        output = self.scan(*full, expected=1)
        self.assertIn("history secret", output)
        self.assertIn("git:", output)

        self.local_rules({"legacy_flat": "forbidden-history-marker", "working_tree_rules": tree_only})
        output = self.scan(*full, expected=1)
        self.assertIn("legacy_flat", output)
        self.assertIn("git:", output)

    def test_empty_and_malformed_local_rules_are_rejected(self) -> None:
        self.repo.commit()
        self.local_rules({"history_rules": {}, "working_tree_rules": {}})
        self.scan("--require-local-rules", expected=1)

        self.local_rules({"working_tree_rules": ["not", "a", "dict"]})
        self.assertIn("working_tree_rules must map rule names to regex strings", self.scan(expected=1))
