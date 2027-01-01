"""Print a self-contained Cloudflare Worker module to stdout."""
import base64
import io
import json
from pathlib import Path
import tarfile

root = Path(__file__).resolve().parents[1]
archive = io.BytesIO()
with tarfile.open(fileobj=archive, mode="w:gz") as bundle:
    for file in ["Cargo.toml", "Cargo.lock", "src/main.rs", "src/remote.rs", "src/github.rs"]:
        bundle.add(root / file, arcname=file)

assets = {
    "/": {"type": "text/html; charset=utf-8", "body": (root / "cloudflare/index.html").read_text()},
    "/install.sh": {"type": "text/plain; charset=utf-8", "body": (root / "quickstart/install.sh").read_text()},
    "/quick-start.ps1": {
        "type": "text/plain; charset=utf-8",
        "filename": "quick-start.ps1",
        "body": (root / "quickstart/quick-start.ps1").read_text(),
    },
    "/dibs-source.tar.gz": {
        "type": "application/gzip",
        "filename": "dibs-source.tar.gz",
        "base64": True,
        "body": base64.b64encode(archive.getvalue()).decode("ascii"),
    },
}
print("const assets = " + json.dumps(assets) + ";")
print((root / "cloudflare/worker.mjs").read_text())
