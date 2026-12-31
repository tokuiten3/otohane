from __future__ import annotations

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

    def hygiene(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "scripts/check_public_hygiene.py", *args],
            cwd=self.root, env=self.env, capture_output=True, text=True, check=False,
        )


class RepoTestCase(unittest.TestCase):
    def setUp(self) -> None:
        root = Path(self.enterContext(tempfile.TemporaryDirectory())) / "repo"
        root.mkdir()
        self.repo = Repo(root)

    def verify(self, result: subprocess.CompletedProcess[str], expected: int = 0) -> str:
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result.stdout
