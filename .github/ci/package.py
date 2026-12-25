"""Package a successful native build with deterministic ZIP entries."""
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import time
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

logs = Path(os.environ["RUNNER_TEMP"]) / "cirnet-ci-logs"
output = Path(os.environ["RUNNER_TEMP"]) / "cirnet-ci-release"
revision = os.environ["CIRNET_TOOLCHAINS_BUILD_REVISION"]
target = os.environ["CI_TARGET"]
epoch = int(os.environ["SOURCE_DATE_EPOCH"])
results = json.loads((logs / "results.json").read_text(encoding="utf-8"))
stages = {"host", "fetch", "checks", "build", "smoke"}
if results != dict.fromkeys(stages, "PASS"):
    raise SystemExit(f"Cannot package an unverified candidate: {results}")

name = "cirnet-toolchains" + (".exe" if target == "x86_64-pc-windows-msvc" else "")
binary = Path(os.environ["CARGO_TARGET_DIR"]) / "release" / name
binary_bytes = binary.read_bytes()
binary_digest = hashlib.sha256(binary_bytes).hexdigest()
if target == "x86_64-pc-windows-msvc":
    verified_digest = (logs / "verified-windows-binary.sha256").read_text(encoding="utf-8").strip()
    if binary_digest != verified_digest:
        raise SystemExit("Windows executable bytes differ from the standard-user smoke test.")
    identity = json.loads((logs / "binary-identity.log").read_text(encoding="utf-8"))
else:
    identity = json.loads(subprocess.check_output([binary, "--identity"]))
if identity["revision"] != revision or identity["protocol"] != 1:
    raise SystemExit("Release binary identity does not match the verified source and protocol.")

output.mkdir(exist_ok=True)
archive = output / f"cirnet-toolchains-{target}-{revision}.zip"
with ZipFile(archive, "w") as bundle:
    for filename, data, mode in (
        ("LICENSE", subprocess.check_output(["git", "show", f"{revision}:LICENSE"]), 0o644),
        (name, binary_bytes, 0o755),
    ):
        member = ZipInfo(filename, time.gmtime(epoch)[:6])
        member.create_system = 3
        member.external_attr = (stat.S_IFREG | mode) << 16
        bundle.writestr(member, data, compress_type=ZIP_DEFLATED, compresslevel=9)

metadata = {
    "schema": 1,
    "source_revision": revision,
    "source_date_epoch": epoch,
    "cargo_lock_sha256": hashlib.sha256(
        subprocess.check_output(["git", "show", f"{revision}:Cargo.lock"])
    ).hexdigest(),
    "target": target,
    "client_identity": identity,
    "executable": {"name": name, "sha256": binary_digest},
    "consumers": {"cli": os.environ["CLI_REVISION"], "testing": os.environ["TESTING_REVISION"]},
    "environment": json.loads((logs / "environment.json").read_text(encoding="utf-8")),
    "verification": results,
}
record = output / "verification.json"
record.write_text(json.dumps(metadata, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
(output / "SHA256SUMS").write_text(
    "".join(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n" for path in (archive, record)),
    encoding="utf-8",
    newline="\n",
)
