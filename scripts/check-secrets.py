"""Check the Git index with Gitleaks, including previously reviewed test data."""
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

reviewed = set(Path("scripts/secret-scan-reviewed.txt").read_text().splitlines())
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp) / "source"
    report = Path(tmp) / "report.json"
    subprocess.run(["git", "checkout-index", "--all", f"--prefix={root}/"], check=True)
    subprocess.run([
        "gitleaks", "dir", ".", "--no-banner", "--redact", "--exit-code", "0",
        "--report-format", "json", "--report-path", str(report),
    ], cwd=root, check=True)
    unknown = 0
    hits = json.loads(report.read_text())
    for hit in hits:
        path = hit["File"]
        lines = (root / path).read_bytes().splitlines(keepends=True)
        block = b"".join(lines[hit["StartLine"]-1:hit["EndLine"]])
        digest = hashlib.sha256(block).hexdigest()
        if f'{hit["RuleID"]} {path} {digest}' not in reviewed:
            print(f'{path}:{hit["StartLine"]} {hit["RuleID"]} requires review')
            unknown += 1
    print(f"{len(hits)} findings, {unknown} unreviewed")
    if unknown:
        raise SystemExit(1)
