"""Scan publishable paths, contents, and git history without printing matched secrets."""
import argparse
import gzip
import io
import json
import re
import subprocess
import sys
import unicodedata
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MAX_EXPANDED = 16 * 1024 * 1024
RULES = {
    "local path": r"(?:/(?:Users|home)/[\w.-]+/|[A-Z]:[\\/]+Users[\\/]|/Volume[s]/|Dropbo[x])",
    "private artifact": r"__CLAUD[E]|\.logic[x]",
    "private tracker": r"\bREQ-[A-Z]+-\d+|\b(?:issue|comment|PR)\s*#\d+|(?<![\w&/#])#\d{3,}\b(?![-\w])|issuecommen[t]-\d+",
    "private host": r"\b[a-z0-9][a-z0-9-]*\.t[s]\.net\b",
    "credential": (
        r"(?:-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----"
        r"|gh[pousr]_[A-Za-z0-9]{30,}"
        r"|github_pat_[\w]{50,}"
        r"|sk-[\w-]{30,}"
        r"|AKIA[A-Z0-9]{16}"
        r"|xox[baprs]-[\w-]{20,}"
        r"|AIza[\w-]{35}"
        r"|hf_[A-Za-z0-9]{30,}"
        r"|https://hooks\.slac[k]\.com/services/[^\s]+"
        r"|https://discor[d]\.com/api/webhooks/[^\s]+"
        r"|\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b"
        r"|https?://[^/\s:@]+:[^/\s@]{8,}@"
        r"|(?:OPENAI|ANTHROPIC|GEMINI|AWS_SECRET_ACCESS|GITHUB|HF|SLACK)[A-Z0-9_]*(?:KEY|TOKEN|SECRET)\s*=\s*[^\s'\"#]{16,}"
        r"|(?:api[_-]?key|password|secret|access_token)\s*[:=]\s*['\"][^'\"\s]{16,}['\"])"
    ),
}
PATH_RULES = {
    "forbidden file": (
        r"(?:^|/)(?:\.en[v](?:\.(?!example$|sample$|template$)[\w.-]+)?|id_rs[a]|id_ed2551[9])(?:\.pub)?$"
        r"|(?:^|/)[^/]+\.(?:ke[y]|pe[m]|p1[2]|pf[x])$"
        r"|(?:^|/)[^/]+\.receipt[s]/"
    ),
}


def local_rules(root=ROOT, rules_file=None):
    """Project-specific names stay in the unpublished .git/info, never in this file."""
    if rules_file is not None:
        path = Path(rules_file)
        if not path.is_file():
            return {}
        return json.loads(path.read_text(encoding="utf-8"))
    located = subprocess.run(
        ["git", "rev-parse", "--git-path", "info/public-hygiene.json"],
        cwd=root, capture_output=True, text=True, check=False,
    )
    path = root / located.stdout.strip()
    if located.returncode or not path.is_file():
        return {}
    return json.loads(path.read_text(encoding="utf-8"))


def split_local_rules(raw):
    """Split local rules into (history_rules, working_tree_rules).

    Accepts either:
      - flat mapping {"label": "regex", ...} (applies to working tree and git history),
      - structured mapping {"history_rules": {...}, "working_tree_rules": {...}}, or
      - hybrid mapping combining top-level flat entries with structured sections.
    """
    if not isinstance(raw, dict):
        raise ValueError("Local public-hygiene rules must be a JSON object")
    history = {}
    working_tree = {}
    for key, value in raw.items():
        if key == "history_rules":
            if not isinstance(value, dict) or not all(
                isinstance(k, str) and isinstance(v, str) for k, v in value.items()
            ):
                raise ValueError("history_rules must map rule names to regex strings")
            history.update(value)
        elif key == "working_tree_rules":
            if not isinstance(value, dict) or not all(
                isinstance(k, str) and isinstance(v, str) for k, v in value.items()
            ):
                raise ValueError("working_tree_rules must map rule names to regex strings")
            working_tree.update(value)
        elif isinstance(key, str) and isinstance(value, str):
            history[key] = value
        else:
            raise ValueError(f"Invalid local hygiene rule entry for {key!r}")
    return history, working_tree


def candidates(root=ROOT):
    if (root / ".git").exists():
        files = subprocess.check_output(
            ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"], cwd=root
        )
        return [root / name.decode() for name in files.split(b"\0") if name]
    return [p for p in root.rglob("*") if p.is_file() or p.is_symlink()]


def flac_metadata(raw):
    """Drop the compressed audio frames, whose bytes match short patterns by chance."""
    offset = 4
    while offset + 4 <= len(raw):
        last = raw[offset] & 0x80
        offset += 4 + int.from_bytes(raw[offset + 1 : offset + 4], "big")
        if last:
            return raw[:offset]
    return raw


def ctc_header(raw):
    """Drop the IEEE-754 float32 matrix after a valid CTC JSON header."""
    split = raw.find(b"\n")
    if split == -1:
        return raw
    try:
        header = json.loads(raw[:split])
        frames = header["frames"]
        labels = header["labels"]
    except (ValueError, KeyError, TypeError):
        return raw
    if (
        isinstance(frames, int)
        and not isinstance(frames, bool)
        and isinstance(labels, list)
        and len(raw) == split + 1 + frames * len(labels) * 4
    ):
        return raw[: split + 1]
    return raw


def expanded_bytes(name, raw):
    suffix = Path(name).suffix
    if suffix == ".npz":
        with zipfile.ZipFile(io.BytesIO(raw)) as archive:
            if sum(entry.file_size for entry in archive.infolist()) > MAX_EXPANDED:
                raise ValueError("Oversized NPZ fixture")
            return b"\n".join(archive.read(entry) for entry in archive.infolist())
    if suffix == ".ctc":
        return ctc_header(raw)
    if raw.startswith(b"fLaC"):
        return flac_metadata(raw)
    if raw.startswith(b"\x1f\x8b"):
        with gzip.GzipFile(fileobj=io.BytesIO(raw)) as stream:
            data = stream.read(MAX_EXPANDED + 1)
        if len(data) > MAX_EXPANDED:
            raise ValueError("Oversized gzip fixture")
        return raw[:1024] + b"\n" + data
    return raw


def expanded(path):
    return expanded_bytes(path.name, path.read_bytes())


def scan_git_history(root, rules, path_rules):
    failures = 0
    revisions = subprocess.check_output(
        ["git", "rev-list", "HEAD"], cwd=root, text=True
    ).splitlines()
    for rev in revisions:
        meta = subprocess.check_output(
            ["git", "show", "-s", "--format=%an <%ae>%n%cn <%ce>%n%B", rev],
            cwd=root, text=True, errors="replace",
        )
        normalized = unicodedata.normalize("NFKC", meta)
        for label, pattern in rules.items():
            for _ in re.finditer(pattern, normalized, re.IGNORECASE):
                print(f"git:{rev[:12]}:meta: {label}")
                failures += 1
        diff_entries = subprocess.check_output(
            ["git", "diff-tree", "--no-commit-id", "--name-status", "-r", "--root", rev],
            cwd=root, text=True, errors="replace",
        ).splitlines()
        changed_paths = []
        for entry in diff_entries:
            parts = entry.split("\t")
            if len(parts) >= 2:
                status, rel = parts[0], parts[-1]
                changed_paths.append((status, rel))
                for label, pattern in path_rules.items():
                    if re.search(pattern, rel, re.IGNORECASE):
                        print(f"git:{rev[:12]}:{rel}: {label}")
                        failures += 1
        patch = subprocess.check_output(
            ["git", "show", "--format=", "--unified=0", "--no-color", rev],
            cwd=root,
        )
        added_lines = [
            line[1:]
            for line in patch.decode("utf-8", "replace").splitlines()
            if line.startswith("+") and not line.startswith("+++ ")
        ]
        if added_lines:
            body = unicodedata.normalize("NFKC", "\n".join(added_lines))
            for label, pattern in rules.items():
                for _ in re.finditer(pattern, body, re.IGNORECASE):
                    print(f"git:{rev[:12]}:diff: {label}")
                    failures += 1
        for status, rel in changed_paths:
            if status == "D":
                continue
            if Path(rel).suffix in {".flac", ".ctc", ".npz", ".gz"}:
                blob = subprocess.check_output(["git", "show", f"{rev}:{rel}"], cwd=root)
                body = unicodedata.normalize(
                    "NFKC",
                    expanded_bytes(rel, blob).replace(b"\x00", b"").decode("utf-8", "replace"),
                )
                for label, pattern in rules.items():
                    for _ in re.finditer(pattern, body, re.IGNORECASE):
                        print(f"git:{rev[:12]}:{rel}: {label}")
                        failures += 1
    return failures, len(revisions)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--local-rules-file",
        help="Explicit path to local public-hygiene.json (used when scanning a materialized snapshot).",
    )
    parser.add_argument(
        "--require-local-rules",
        action="store_true",
        help="Fail when .git/info/public-hygiene.json is missing or empty.",
    )
    parser.add_argument(
        "--git-history",
        action="store_true",
        help="Also scan commit metadata, paths, and added diff lines reachable from HEAD.",
    )
    args = parser.parse_args(argv)

    failures = 0
    files = candidates()
    raw_extra = local_rules(rules_file=args.local_rules_file)
    try:
        history_extra, working_tree_extra = split_local_rules(raw_extra)
    except ValueError as err:
        print(f"Public hygiene: {err}")
        return 1
    local_count = len(history_extra) + len(working_tree_extra)
    if args.require_local_rules and local_count == 0:
        print("Public hygiene: local rules (.git/info/public-hygiene.json) are required but missing or empty")
        return 1
    working_tree_rules = {**history_extra, **working_tree_extra, **RULES}
    history_rules = {**history_extra, **RULES}
    for path in files:
        rel = path.relative_to(ROOT).as_posix()
        for label, pattern in PATH_RULES.items():
            if re.search(pattern, rel, re.IGNORECASE):
                print(f"{rel}:0: {label}")
                failures += 1
        if path.is_symlink():
            print(f"{rel}: symlink")
            failures += 1
            continue
        if not path.is_file():
            continue
        raw = expanded(path)
        body = raw.replace(b"\x00", b"").decode("utf-8", "replace")
        data = unicodedata.normalize("NFKC", f"{rel}\n{body}")
        for label, pattern in working_tree_rules.items():
            for match in re.finditer(pattern, data, re.IGNORECASE):
                line = data.count("\n", 0, match.start())
                print(f"{rel}:{line}: {label}")
                failures += 1
    history_note = ""
    if args.git_history:
        history_failures, commits = scan_git_history(ROOT, history_rules, PATH_RULES)
        failures += history_failures
        history_note = f", {commits} commits"
    print(f"Public hygiene: {len(files)} files, {local_count} local rules{history_note}, {failures} findings")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
