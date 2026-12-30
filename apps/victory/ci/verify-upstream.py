"""Check that packaging has not changed Leila's original release sources."""
import subprocess
import sys
import tomllib
from pathlib import Path

UPSTREAM = "c94ac0318bdeeb22b30ead179509556f5b0c8f2c"

def tree(ref):
    raw = subprocess.check_output(["git", "ls-tree", "-rz", ref])
    result = {}
    for entry in raw.split(b"\0"):
        if entry:
            meta, path = entry.split(b"\t", 1)
            result[path.decode()] = meta.decode()
    return result

original = tree(UPSTREAM)
current = tree(sys.argv[1] if len(sys.argv) > 1 else "HEAD")
changed = [p for p, meta in original.items() if current.get(p) != meta]
if changed:
    raise SystemExit("Upstream files differ: " + ", ".join(changed))
for retired in ("engine/", "launcher/", "scripts/"):
    if any(p.startswith(retired) for p in current):
        raise SystemExit("Retired upstream files remain: " + retired)
print(f"PASS: all {len(original)} upstream release files have identical Git objects")

def registry(path):
    data = tomllib.loads(Path(path).read_text(encoding="utf-8"))
    return {(p["name"], p["version"], p["source"]): p
            for p in data["package"] if "source" in p}

native = registry("Launcher/src-tauri/Cargo.lock")
assert native == registry("Cargo.lock"), "Upstream launcher dependencies changed"
print(f"PASS: all {len(native)} upstream launcher registry entries are preserved")
for path in Path("Engine/Source/Formats/src").rglob("*"):
    if path.is_file():
        copied = Path("crates/victory-formats/src") / path.relative_to("Engine/Source/Formats/src")
        assert copied.read_bytes() == path.read_bytes(), f"Format source changed: {path}"
print("PASS: compatibility format sources match the native engine")
for path in ("Cargo.toml", "Cargo.lock", "apps/victory/Cargo.toml",
             "apps/victory/src/main.rs", "crates/victory-formats/Cargo.toml",
             "crates/victory-formats/src/bcpack-tables.bin"):
    assert Path(path).is_file(), f"XSEmu required file missing: {path}"
print("PASS: XSEmu import files and format table exist")

original_features = set(tomllib.loads(Path("Launcher/src-tauri/Cargo.toml").read_text())["dependencies"]["windows"]["features"])
adapter_features = set(tomllib.loads(Path("apps/victory/Cargo.toml").read_text())["dependencies"]["windows"]["features"])
assert original_features == adapter_features, "Launcher Windows API features differ"
print("PASS: XSEmu exposes all original Windows API features")
