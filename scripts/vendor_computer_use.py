import argparse
import base64
import gzip
import hashlib
import json
from pathlib import Path
import tarfile

ARCHIVE_SHA512 = (
    "xDCqvaDGL1xuQDf1AbkHmmd6lqo91eNs1XUe30CuXNMm5t4jb2Ety8AQRsy4VH8PoMo3iisEofVJKH+xF4BZ9Q=="
)
OUTPUT = Path(__file__).resolve().parents[1] / "crates/runtime/assets/open-computer-use"
MAC_APP = "Open Computer Use.app"


def build(source):
    if hashlib.sha512(source.read_bytes()).digest() != base64.b64decode(ARCHIVE_SHA512):
        raise ValueError("Expected the open-computer-use 1.1.7 npm archive")
    OUTPUT.mkdir(parents=True, exist_ok=True)
    with tarfile.open(source, "r:gz") as archive:
        for name in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
            (OUTPUT / name).write_bytes(archive.extractfile(f"package/{name}").read())
        for system in ("windows", "linux"):
            for cpu in ("amd64", "arm64"):
                program = "open-computer-use" + (".exe" if system == "windows" else "")
                prefix = f"package/dist/{system}/{cpu}/"
                pack(archive, f"{system}-{cpu}", prefix, [prefix + program])
        pack(archive, "macos", "package/dist/", sorted(
            name for name in archive.getnames()
            if name.startswith(f"package/dist/{MAC_APP}/")
        ))


def pack(archive, target, prefix, paths):
    files = []
    with (OUTPUT / f"{target}.gz").open("wb") as out:
        with gzip.GzipFile(filename="", mode="wb", fileobj=out, mtime=0) as stream:
            for name in paths:
                member = archive.getmember(name)
                if not member.isfile():
                    raise ValueError(name)
                data = archive.extractfile(member).read()
                files.append(dict(
                    path=name.removeprefix(prefix),
                    executable=bool(member.mode & 0o111),
                    bytes=len(data),
                    sha256=hashlib.sha256(data).hexdigest(),
                ))
                stream.write(data)
    (OUTPUT / f"{target}.json").write_bytes((json.dumps(files, indent=2) + "\n").encode())


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    build(parser.parse_args().archive)
