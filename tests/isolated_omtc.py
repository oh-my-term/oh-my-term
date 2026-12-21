import json
import shutil
import subprocess
import tempfile
from contextlib import contextmanager
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]


def build_omtc():
    build = subprocess.run(
        ["cargo", "build", "--locked", "-p", "omtc", "--bin", "omtc",
         "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, check=True,
    )
    for line in build.stdout.splitlines():
        message = json.loads(line)
        if (message.get("reason") == "compiler-artifact"
                and message["target"]["name"] == "omtc" and message.get("executable")):
            return Path(message["executable"]).resolve(strict=True)
    raise RuntimeError("Cargo did not report an omtc executable")


@contextmanager
def isolated_omtc(binary=None):
    source = binary or build_omtc()
    with tempfile.TemporaryDirectory(prefix="omt-device-binary-") as directory:
        candidate = Path(directory) / "omtc"
        shutil.copyfile(source, candidate)
        candidate.chmod(0o755)
        yield candidate
