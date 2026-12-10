import os
import re
import shutil
import sys

KEEP = "\x00KEEP\x00"
FIXES = [
    ("crates/leila-hle/src/modules/dstorage/store.rs",
     'const MAGIC: &[u8; 16] = b"leila dstorage\\0\\0\\0";',
     'const MAGIC: &[u8; 16] = b"leila dstorage\\0\\0";'),
    ("crates/leila-hle/src/modules/gameinput.rs",
     'id[..4].copy_from_slice(b"leila");',
     'id[..5].copy_from_slice(b"leila");'),
]
BINARY = {".png", ".ico", ".bin", ".dxil", ".dll", ".exe", ".zip", ".wav", ".ogg", ".opus", ".ttf", ".otf", ".jpg", ".gif", ".pdb", ".lib"}


def name(part):
    return part.replace("LARP", "LEILA").replace("Larp", "Leila").replace("larp", "leila")


def text(s):
    s = s.replace("larpcity", KEEP)
    s = re.sub(r"(?<![A-Za-z0-9_])(larp|LARP|Larp)( {2,})", lambda m: name(m.group(1)) + m.group(2)[1:], s)
    s = s.replace("LARP", "LEILA").replace("Larp", "Leila").replace("larp", "leila")
    return s.replace(KEEP, "larpcity")


def main(src, dst):
    if os.path.exists(dst):
        shutil.rmtree(dst)
    for root, dirs, files in os.walk(src):
        rel = os.path.relpath(root, src)
        out = dst if rel == "." else os.path.join(dst, *[name(p) for p in rel.split(os.sep)])
        os.makedirs(out, exist_ok=True)
        for f in files:
            a = os.path.join(root, f)
            b = os.path.join(out, name(f))
            if os.path.splitext(f)[1].lower() in BINARY:
                shutil.copyfile(a, b)
                continue
            raw = open(a, "rb").read()
            try:
                s = raw.decode("utf-8")
            except UnicodeDecodeError:
                shutil.copyfile(a, b)
                continue
            open(b, "wb").write(text(s).encode("utf-8"))
    for path, old, new in FIXES:
        p = os.path.join(dst, *path.split("/"))
        s = open(p, encoding="utf-8").read()
        if s.count(old) != 1:
            sys.exit("rename: fix not found in " + path)
        open(p, "w", encoding="utf-8", newline="").write(s.replace(old, new))
    left = []
    for root, _, files in os.walk(dst):
        for f in files:
            if f.endswith(".rs"):
                s = open(os.path.join(root, f), encoding="utf-8", errors="ignore").read()
                for m in re.finditer(r'b"leila[^"]*"', s):
                    left.append(os.path.join(root, f) + ": " + m.group(0))
    for l in left:
        print("check byte string:", l)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
