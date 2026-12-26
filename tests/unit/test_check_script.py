from __future__ import annotations

import gzip
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPTS = ("check", "check_public_hygiene.py", "formal-check")


class Repo:
    def __init__(self, root: Path):
        self.root = root
        self.tools = self.root.parent / "bin"
        self.tools.mkdir(parents=True)
        self.env = {
            key: value for key, value in os.environ.items()
            if not key.startswith(("OTOHANE_", "GIT_"))
        }
        self.env.update(
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            PATH=f'{self.tools}:{self.env["PATH"]}',
        )
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "test")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "core.hooksPath", os.devnull)
        self.write_tool("cargo", "exit 0")
        for name in SCRIPTS:
            self.write(f"scripts/{name}", (REPO / "scripts" / name).read_bytes())
        self.write("Cargo.toml", "[workspace]\nmembers = []\n")
        self.write("project.txt", "base\n")

    def write(self, path: str, content: bytes | str) -> Path:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(content if isinstance(content, bytes) else content.encode())
        return file

    def write_tool(self, name: str, source: str) -> None:
        path = self.tools / name
        path.write_text("#!/bin/sh\nset -eu\n" + source + "\n")
        path.chmod(0o755)

    def git(self, *args: str) -> str:
        return subprocess.check_output(
            ["git", *args], cwd=self.root, env=self.env, text=True,
        ).strip()

    def commit(self) -> str:
        self.git("add", "-A")
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def check(self, *args: str, hook_input: str | None = None, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "scripts/check", *args],
            cwd=self.root, env={**self.env, **env},
            input=hook_input, capture_output=True, text=True, check=False,
        )

    def push(self, tip: str, base: str, ref: str = "main", *args: str) -> subprocess.CompletedProcess[str]:
        return self.check("--pre-push", *args, hook_input=f"HEAD {tip} refs/heads/{ref} {base}\n")


class CheckScriptTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        root = Path(self._tmp.name) / "repo"
        root.mkdir()
        self.repo = Repo(root)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def verify(self, result: subprocess.CompletedProcess[str], expected: int = 0) -> str:
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result.stdout

    def test_staged_and_changed_check_their_own_file_contents(self) -> None:
        repo = self.repo
        repo.write("README.md", "[input](project.txt)\n")
        repo.commit()
        repo.write("README.md", "[missing](missing.txt)\n")
        repo.git("add", "README.md")
        repo.write("README.md", "[input](project.txt)\n")

        self.assertIn("リンク先がありません: missing.txt", self.verify(repo.check("--staged"), 1))
        self.verify(repo.check("--changed", "HEAD"))

        repo.write("README.md", "# staged\n")
        repo.git("add", "README.md")
        repo.write("README.md", "[missing](missing.txt)\n")
        self.verify(repo.check("--staged"))
        self.assertIn("リンク先がありません: missing.txt", self.verify(repo.check("--changed", "HEAD"), 1))

    def test_staged_tests_run_when_the_worktree_file_is_missing(self) -> None:
        repo = self.repo
        repo.commit()
        test = repo.write(
            "tests/unit/test_staged.py",
            "import unittest\nclass T(unittest.TestCase):\n    def test_fail(self):\n        self.fail('boom')\n",
        )
        repo.git("add", str(test))
        test.unlink()

        result = repo.check("--staged", "--with-tests")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("boom", result.stdout + result.stderr)

    def test_stage_materializes_raw_index_blobs_and_uses_alternate_index(self) -> None:
        repo = self.repo
        repo.write(".gitattributes", "README.md export-ignore\n")
        repo.write("README.md", "# base\n")
        repo.commit()
        alternate = repo.root.parent / "index"
        repo.env["GIT_INDEX_FILE"] = str(alternate)
        repo.git("read-tree", "HEAD")
        repo.write("README.md", "[deleted](absent.txt)\n")
        repo.git("add", "README.md")
        repo.write("README.md", "# worktree\n")

        self.assertIn("リンク先がありません: absent.txt", self.verify(repo.check("--staged"), 1))

    def test_pre_push_checks_non_head_and_new_main_without_dirty_worktree(self) -> None:
        repo = self.repo
        repo.write("README.md", "# base\n")
        base = repo.commit()
        repo.write("README.md", "[missing](absent.txt)\n")
        broken = repo.commit()
        repo.write("README.md", "# current HEAD\n")
        head = repo.commit()
        repo.write("README.md", "[missing](dirty.txt)\n")

        self.assertIn("リンク先がありません: absent.txt", self.verify(repo.push(broken, base), 1))
        self.assertIn("リンク先がありません: absent.txt", self.verify(repo.push(broken, "0" * 40), 1))
        self.verify(repo.push(head, base))
        self.assertEqual(self.verify(repo.push(broken, base, "topic")), "")
        result = repo.push("1" * 40, base)
        self.verify(result, 1)
        self.assertIn("検査対象を読み取れません", result.stderr)

    def test_unborn_staged_and_unmerged_index(self) -> None:
        repo = self.repo
        repo.write("README.md", "[missing](absent.txt)\n")
        repo.git("add", "-A")
        self.assertIn("リンク先がありません: absent.txt", self.verify(repo.check("--staged"), 1))
        repo.write("README.md", "base\n")
        repo.commit()
        repo.git("switch", "-qc", "other")
        repo.write("README.md", "other\n")
        repo.commit()
        repo.git("switch", "-q", "main")
        repo.write("README.md", "main\n")
        repo.commit()
        subprocess.run(
            ["git", "merge", "--no-edit", "other"], cwd=repo.root, env=repo.env,
            capture_output=True, check=False,
        )
        result = repo.check("--staged")
        self.verify(result, 1)
        self.assertIn("write-tree", result.stderr)

    def test_formal_model_changes_select_tlc_only_with_tests(self) -> None:
        repo = self.repo
        repo.write("formal/model/Model.tla", "original\n")
        repo.commit()
        repo.write("formal/model/Model.tla", "changed\n")
        self.assertIn(
            "scripts/formal-check model",
            self.verify(repo.check("--changed", "HEAD", "--dry-run", "--with-tests")),
        )
        self.assertNotIn("scripts/formal-check", self.verify(repo.check("--changed", "HEAD", "--dry-run")))
        self.assertIn("scripts/formal-check", self.verify(repo.check("--all", "--dry-run")))

    def test_markdown_links_are_checked_after_link_target_is_removed(self) -> None:
        repo = self.repo
        repo.write(
            "README.md",
            "[keep](project.txt?view=raw#section)\n"
            "[remove](deleted%20file.txt)\n"
            "[external](https://example.invalid/page)\n",
        )
        target = repo.write("deleted file.txt", "remove\n")
        repo.commit()
        target.unlink()
        self.assertIn(
            "README.md:2: リンク先がありません: deleted file.txt",
            self.verify(repo.check("--changed", "HEAD"), 1),
        )

    def test_markdown_anchors_are_checked_for_same_and_cross_file_links(self) -> None:
        repo = self.repo
        repo.write(
            "README.md",
            "# Title\n\n## Install\n\n## AI エージェントから使う\n\n"
            "[ok-en](#install)\n[ok-ja](#ai-エージェントから使う)\n",
        )
        repo.write(
            "docs/guide.md",
            "[ok](../README.md#install)\n[bad](../README.md#requirements)\n[bad-local](#missing)\n",
        )
        repo.commit()
        output = self.verify(repo.check("--all"), 1)
        self.assertIn("docs/guide.md:2: 見出しアンカーがありません: ../README.md#requirements", output)
        self.assertIn("docs/guide.md:3: 見出しアンカーがありません: #missing", output)
        self.assertNotIn("README.md:", output)

    def test_rust_path_expect_and_clone_policy_ignore_literals_and_test_fixtures(self) -> None:
        repo = self.repo
        repo.write("Cargo.toml", '[workspace]\nmembers = ["crates/cli"]\n')
        repo.write("crates/cli/Cargo.toml", '[package]\nname = "otohane-cli"\n')
        rust = "crates/cli/src/lib.rs"
        repo.write(rust, "")
        repo.commit()
        repo.write(
            rust,
            'const SAMPLE: &str = r#".parent().expect(\\"parent\\")"#;\n'
            '// f.parent().expect("parent");\n'
            '#[cfg(test)] mod tests { fn f(p: &std::path::Path) { p.parent().expect("parent"); } }\n',
        )
        repo.write("scripts/clone.py", '# Path("src").hardlink_to("dst")\n')
        repo.write("tests/unit/test_link_fixture.py", 'Path("dst").symlink_to("src")\n')
        self.verify(repo.check("--changed", "HEAD"))

        repo.write(rust, 'fn f(p: &std::path::Path) { p.parent() /* reason */ .expect("parent"); }\n')
        repo.write("scripts/clone.py", 'Path("dst").hardlink_to("src")\nPath("dst").symlink_to("src")\n')
        output = self.verify(repo.check("--changed", "HEAD"), 1)
        self.assertIn(rust + ":1", output)
        self.assertIn("scripts/clone.py:1:", output)
        self.assertIn("scripts/clone.py:2:", output)
        self.assertNotIn("tests/unit/test_link_fixture.py:1:", output)

    def test_soundcraft_all_runs_with_single_thread_and_fails_on_missing_named_tests(self) -> None:
        repo = self.repo
        runner = REPO / "scripts/run_case.sh"
        repo.write_tool(
            "cargo",
            '''case " $* " in
  *" --list "*)
    case " $* " in
      *"::separate_speaker_stems_sum_to_the_voice_bus_with_only_active_regions "*) printf '0 tests, 0 benchmarks\\n' ;;
      *) printf 'fixture: test\\n' ;;
    esac ;;
  *" --test-threads=1 "*) exit 0 ;;
  *) exit 3 ;;
esac''',
        )
        result = subprocess.run(
            ["sh", str(runner), "soundcraft-all"],
            env={**repo.env, "SOUNDCRAFT_TEST_BINARY": sys.executable},
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("テストが見つかりません:", result.stderr)
        self.assertIn("separate_speaker_stems_sum_to_the_voice_bus_with_only_active_regions", result.stderr)

    def test_public_hygiene_checks_untracked_content_without_echoing_tokens(self) -> None:
        repo = self.repo
        repo.commit()
        token = "ghp_" + "a" * 36
        repo.write("notes.txt", "\n".join([token, "secret-codename", "/Use" + "rs/demo/file"]))
        (repo.root / ".git/info/public-hygiene.json").write_text('{"codename": "secret-codename"}')
        result = subprocess.run(
            [sys.executable, "scripts/check_public_hygiene.py"],
            cwd=repo.root, capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("1 local rules, 3 findings", result.stdout)
        self.assertNotIn("secret-codename", result.stdout)
        self.assertNotIn(token, result.stdout)

    def test_public_hygiene_checks_private_artifacts_and_gzip_contents(self) -> None:
        repo = self.repo
        repo.commit()
        private = "\n".join(["/Volu" + "mes/disk/take", "Drop" + "box", "__CLA" + "UDE", "mix.log" + "icx"])
        repo.write("notes.txt", private)
        repo.write("packed.bin", gzip.compress(private.encode()))
        result = subprocess.run(
            [sys.executable, "scripts/check_public_hygiene.py"],
            cwd=repo.root, capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("8 findings", result.stdout)
        self.assertIn("packed.bin", result.stdout)

    def test_staged_check_enforces_local_public_hygiene_rules(self) -> None:
        repo = self.repo
        repo.commit()
        (repo.root / ".git/info/public-hygiene.json").write_text('{"codename": "secret-codename"}')
        repo.write("notes.txt", "secret-codename\n")
        repo.git("add", "notes.txt")
        output = self.verify(repo.check("--staged"), 1)
        self.assertIn("1 local rules, 1 findings", output)
        self.assertNotIn("secret-codename", output)
