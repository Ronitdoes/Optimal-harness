import gzip
import hashlib
import json
from pathlib import Path
import sys
from zipfile import ZipFile

VERSION = "0.79.3"
ASSETS = Path(__file__).resolve().parents[1] / "crates/runtime/assets/cua-driver"
WHEELS = {
    "windows-amd64": ("win_amd64", "2e04b6e2ae801570ddce48a1d87fa900cc3c8c6bf87e35b46891ace6529e1b6d"),
    "windows-arm64": ("win_arm64", "196701a19a8520fc331e0c92985c6c4257c9f09cf919f619335360f0ff447246"),
    "linux-amd64": ("manylinux_2_31_x86_64", "24d4e659bad7e66734a235b8719666c04a95ca02af83f396c187b62a24d5ae16"),
    "linux-arm64": ("manylinux_2_31_aarch64", "97daa94228359a5f11165d63677fc9a7ec5340cda0dd9d1bfc367c275a801ce8"),
    "macos": ("macosx_13_0_universal2", "f1af2b97915f2e94a8a4de72ea8d322fe73733bbe31f788ba76ba50416a19b8b"),
}


def vendor(folder):
    ASSETS.mkdir(parents=True, exist_ok=True)
    license_text = None
    for target, (platform, expected) in WHEELS.items():
        name = f"cua_driver-{VERSION}"
        wheel = folder / f"{name}-py3-none-{platform}.whl"
        if hashlib.sha256(wheel.read_bytes()).hexdigest() != expected:
            raise ValueError(f"Unexpected wheel digest for {target}")
        executable = "cua-driver.exe" if platform.startswith("win") else "cua-driver"
        with ZipFile(wheel) as archive:
            data = archive.read(f"cua_driver/bin/{executable}")
            terms = archive.read(f"{name}.dist-info/licenses/LICENSE").replace(b"\r\n", b"\n")
            if license_text is not None and license_text != terms:
                raise ValueError("License mismatch")
            license_text = terms
        manifest = [{"path": executable, "executable": True, "bytes": len(data),
                     "sha256": hashlib.sha256(data).hexdigest()}]
        (ASSETS / f"{target}.json").write_bytes((json.dumps(manifest, indent=2) + "\n").encode())
        with (ASSETS / f"{target}.gz").open("wb") as output:
            with gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0) as payload:
                payload.write(data)
    (ASSETS / "LICENSE").write_bytes(license_text)


if __name__ == "__main__":
    vendor(Path(sys.argv[1]))
