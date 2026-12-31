from __future__ import annotations

import subprocess
import sys

from support import REPO, RepoTestCase


class CheckScriptTests(RepoTestCase):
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

    def test_toolchain_changes_check_the_workspace(self) -> None:
        repo = self.repo
        repo.write("Cargo.toml", '[workspace]\nmembers = ["crates/cli"]\n')
        repo.write("crates/cli/Cargo.toml", '[package]\nname = "otohane-cli"\n')
        repo.write("rust-toolchain.toml", '[toolchain]\nchannel = "stable"\n')
        repo.commit()
        repo.write("rust-toolchain.toml", '[toolchain]\nchannel = "beta"\n')
        output = self.verify(repo.check("--changed", "HEAD", "--with-tests", "--dry-run"))
        for command in ("cargo fmt", "cargo clippy", "cargo test"):
            self.assertIn(command, output)
        self.assertIn("--workspace", output)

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

    def test_soundcraft_runner_uses_one_thread_and_fails_when_a_target_has_no_tests(self) -> None:
        repo = self.repo
        repo.write_tool(
            "cargo",
            '''case " $* " in
  *" -p otohane-render --lib -- "*" --list "*) printf '0 tests, 0 benchmarks\\n' ;;
  *" --list "*) printf 'fixture: test\\n' ;;
  *" --test-threads=1 "*) exit 0 ;;
  *) exit 3 ;;
esac''',
        )
        result = subprocess.run(
            ["sh", str(REPO / "scripts/soundcraft-tests.sh")],
            env={**repo.env, "SOUNDCRAFT_TEST_BINARY": sys.executable},
            capture_output=True, text=True, check=False,
        )
        self.verify(result, 1)
        self.assertIn("テストが見つかりません: -p otohane-render --lib", result.stderr)

    def test_staged_check_enforces_local_public_hygiene_rules(self) -> None:
        repo = self.repo
        repo.commit()
        (repo.root / ".git/info/public-hygiene.json").write_text('{"codename": "secret-codename"}')
        repo.write("notes.txt", "secret-codename\n")
        repo.git("add", "notes.txt")
        output = self.verify(repo.check("--staged"), 1)
        self.assertIn("1 local rules, 1 findings", output)
        self.assertNotIn("secret-codename", output)
