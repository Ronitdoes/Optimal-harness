"""Build and verify internal Optimal packages on Apple silicon or Ubuntu amd64."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
APP_ID = "io.github.ronitdoes.Optimal"
BIN = "optimal-desktop"
MAC_MIN = "15.0"
NOTICES = (
    ROOT / "apps/desktop/assets/fonts/OFL-IBM-Plex.txt",
    ROOT / "crates/providers/assets/OPENCODE-LICENSE",
)


def run(*args, cwd=ROOT):
    return subprocess.run(
        args, check=True, cwd=cwd, stdout=subprocess.PIPE, text=True, encoding="utf-8"
    ).stdout.strip()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def version_parts(version):
    match = re.fullmatch(r"(\d+\.\d+\.\d+)(?:-([\w.-]+))?(\+[\w.-]+)?", version, re.ASCII)
    require(match and "_" not in version, f"Unexpected Cargo version {version!r}")
    numeric, prerelease, build = match.groups()
    deb = numeric + ("~" + prerelease if prerelease else "") + (build or "")
    return numeric, deb


def build(mac, debug, offline):
    rust = run("rustc", "-vV").splitlines()
    host = "aarch64-apple-darwin" if mac else "x86_64-unknown-linux-gnu"
    require("release: 1.101.0" in rust and f"host: {host}" in rust,
            f"Use Rust 1.101.0 on {host}")
    flags = ["--locked"] + (["--offline"] if offline else [])
    metadata = json.loads(run("cargo", "metadata", *flags, "--no-deps", "--format-version", "1"))
    package, = [item for item in metadata["packages"] if item["name"] == BIN]
    version = package["version"]
    version_parts(version)
    if mac:
        os.environ["MACOSX_DEPLOYMENT_TARGET"] = MAC_MIN
    messages = run("cargo", "build", *flags, *([] if debug else ["--release"]),
                   "-p", BIN, "--bin", BIN, "--message-format=json-render-diagnostics")
    binary, = [
        Path(msg["executable"]) for msg in map(json.loads, messages.splitlines())
        if msg.get("reason") == "compiler-artifact" and msg["package_id"] == package["id"]
        and msg["target"]["name"] == BIN and msg.get("executable")
    ]
    if mac:
        require(run("lipo", "-archs", binary) == "arm64", "Expected a native arm64 executable")
    else:
        with binary.open("rb") as stream:
            header = stream.read(20)
        require(header[:6] == b"\x7fELF\x02\x01" and header[18:20] == b"\x3e\x00",
                "Expected a little-endian x86-64 ELF executable")
    verify_version(binary, version)
    return binary, version


def verify_version(binary, version):
    require(run(binary, "--version") == f"{BIN} {version}", "Packaged executable version mismatch")


def install(source, path, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, path)
    path.chmod(mode)


def notices(folder):
    for notice in NOTICES:
        install(notice, folder / notice.name)


def icon_svg():
    source = (ROOT / "apps/desktop/assets/theta.svg").read_text(encoding="utf-8")
    require('viewBox="0 0 512 512"' in source and "currentColor" in source,
            "Update the icon framing for the new theta asset")
    glyph = source.split(">", 1)[1].rsplit("</svg>", 1)[0].replace("currentColor", "#f2ca8e")
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'
            '<rect x="36" y="36" width="440" height="440" rx="100" fill="#161617"/>'
            f'<g transform="translate(96 96) scale(.625)">{glyph}</g></svg>\n')


def dependency_list(output):
    values = [line.partition("=")[2].strip() for line in output.splitlines()
              if line.startswith("shlibs:Depends=")]
    require(len(values) == 1 and values[0], "dpkg-shlibdeps returned no runtime dependencies")
    deps = values[0].split(", ")
    for lib in ("lsof", "libvulkan1", "libegl1", "libwayland-client0", "libwayland-cursor0",
                "libwayland-egl1", "libxkbcommon0", "libfontconfig1"):
        if not any(dep.split()[0] == lib for dep in deps):
            deps.append(lib)
    return ", ".join(deps)


def stage_browser_engine(source, destination):
    if source is None:
        return
    require(source.is_dir(), f"Browser engine directory not found: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(source, destination, symlinks=True)


def stage_deb(root, binary, browser_engine=None):
    install(binary, root / "usr/bin" / BIN, 0o755)
    stage_browser_engine(browser_engine, root / "usr/lib" / BIN / "browser-engine")
    share = root / "usr/share"
    notices(share / "doc" / BIN)
    icon = share / "icons/hicolor/scalable/apps" / f"{APP_ID}.svg"
    icon.parent.mkdir(parents=True)
    icon.write_text(icon_svg(), encoding="utf-8")
    desktop = share / "applications" / f"{APP_ID}.desktop"
    desktop.parent.mkdir()
    desktop.write_text(f"""[Desktop Entry]
Type=Application
Name=Optimal
Comment=Work on a software project with an AI assistant
Exec={BIN}
Icon={APP_ID}
Terminal=false
Categories=Development;
StartupWMClass={APP_ID}
""", encoding="utf-8")
    return desktop


def build_deb(work, binary, version, artifact, browser_engine=None):
    root = work / "debian" / BIN
    desktop = stage_deb(root, binary, browser_engine)
    run("desktop-file-validate", desktop)
    source = work / "debian/control"
    source.write_text(f"Source: {BIN}\n\nPackage: {BIN}\nArchitecture: amd64\n", encoding="ascii")
    control = root / "DEBIAN/control"
    control.parent.mkdir()
    program = (root / "usr/bin" / BIN).relative_to(work)
    deps = dependency_list(run("dpkg-shlibdeps", "-O", program, cwd=work))
    _, deb_version = version_parts(version)
    control.write_text(f"""Package: {BIN}
Version: {deb_version}
Architecture: amd64
Section: devel
Priority: optional
Maintainer: Optimal contributors
Depends: {deps}
Recommends: xdg-desktop-portal, gnome-keyring
Description: Optimal desktop coding assistant
 Internal preview for Wayland desktops.
""", encoding="utf-8")
    run("dpkg-deb", "--root-owner-group", "--build", root, artifact)
    for field, expected in (("Package", BIN), ("Architecture", "amd64"), ("Version", deb_version)):
        require(run("dpkg-deb", "-f", artifact, field) == expected, f"Invalid Debian {field}")
    extracted = work / "extracted"
    run("dpkg-deb", "-x", artifact, extracted)
    for path in (root / "usr").rglob("*"):
        if path.is_file() and not path.is_symlink():
            require(digest(path) == digest(extracted / path.relative_to(root)),
                    f"Package changed {path.name}")
    verify_version(extracted / "usr/bin" / BIN, version)


def bundle_info(version):
    numeric, _ = version_parts(version)
    return {
        "CFBundleIdentifier": APP_ID,
        "CFBundleName": "Optimal",
        "CFBundleDisplayName": "Optimal",
        "CFBundleExecutable": BIN,
        "CFBundleIconFile": "Optimal.icns",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": numeric,
        "CFBundleVersion": numeric,
        "LSMinimumSystemVersion": MAC_MIN,
        "LSApplicationCategoryType": "public.app-category.developer-tools",
        "NSHighResolutionCapable": True,
    }


def mac_icon(work, resources):
    source = work / "Optimal.svg"
    source.write_text(icon_svg(), encoding="utf-8")
    icons = work / "Optimal.iconset"
    icons.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            pixels = str(size * scale)
            name = f"icon_{size}x{size}" + ("@2x" if scale == 2 else "") + ".png"
            run("rsvg-convert", "-w", pixels, "-h", pixels, "-o", icons / name, source)
    run("iconutil", "-c", "icns", icons, "-o", resources / "Optimal.icns")


def stage_app(app, binary, version, browser_engine=None):
    contents = app / "Contents"
    install(binary, contents / "MacOS" / BIN, 0o755)
    stage_browser_engine(browser_engine, contents / "Resources/browser-engine")
    notices(contents / "Resources/licenses")
    (contents / "Info.plist").write_bytes(plistlib.dumps(bundle_info(version)))
    return contents


def dmg_size_mb(volume):
    total_bytes = sum(
        path.stat().st_size for path in volume.rglob("*")
        if not path.is_symlink() and path.is_file()
    )
    mib = 1024 * 1024
    return max(64, (total_bytes * 2 + mib - 1) // mib + 64)


def build_dmg(work, binary, version, artifact, identity, profile, smoke=False, history=None,
              browser_engine=None):
    volume = work / "volume"
    app = volume / "Optimal.app"
    contents = stage_app(app, binary, version, browser_engine)
    mac_icon(work, contents / "Resources")
    run("plutil", "-lint", contents / "Info.plist")
    signing = ["--sign", identity, "--timestamp"] if identity else ["--sign", "-"]
    run("codesign", "--force", "--options", "runtime", *signing, app)
    run("codesign", "--verify", "--strict", app)
    (volume / "Applications").symlink_to("/Applications", target_is_directory=True)
    run("hdiutil", "create", "-srcfolder", volume, "-size", f"{dmg_size_mb(volume)}m",
        "-volname", "Optimal", "-format", "UDZO", artifact)
    if identity:
        run("codesign", *signing, artifact)
        reply = json.loads(run("xcrun", "notarytool", "submit", artifact, "--keychain-profile",
                               profile, "--wait", "--output-format", "json"))
        require(reply.get("status") == "Accepted", f"Notarization failed: {reply.get('id')}")
        run("xcrun", "stapler", "staple", artifact)
        run("xcrun", "stapler", "validate", artifact)
        run("codesign", "--verify", "--strict", artifact)
    run("hdiutil", "verify", artifact)
    mount = work / "mounted"
    mount.mkdir()
    run("hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, artifact)
    try:
        bundled = mount / "Optimal.app"
        run("codesign", "--verify", "--strict", bundled)
        verify_version(bundled / "Contents/MacOS" / BIN, version)
        if identity:
            run("spctl", "--assess", "--type", "execute", bundled)
        if history is not None:
            subprocess.run([sys.executable, "-B", ROOT / "packaging/qualify_unix.py",
                            bundled / "Contents/MacOS" / BIN, history.resolve(strict=True),
                            work / "macos-qualification.json"], check=True, timeout=660, cwd=work)
        elif smoke:
            subprocess.run([bundled / "Contents/MacOS" / BIN, "--data-dir", work / "profile",
                            "--service-smoke"], check=True, timeout=90, cwd=work)
    finally:
        for attempt in range(5):
            try:
                run("hdiutil", "detach", mount)
                break
            except subprocess.CalledProcessError:
                if attempt == 4:
                    run("hdiutil", "detach", "-force", mount)
                else:
                    time.sleep(1)


def digest(path):
    hasher = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def finalize(artifact, destination, revision):
    checksum = digest(artifact)
    sidecar = artifact.with_name(artifact.name + ".sha256")
    sidecar.write_bytes(f"{checksum}  {artifact.name}\n".encode("ascii"))
    commit = artifact.with_name(artifact.name + ".commit")
    commit.write_bytes(f"{revision}\n".encode("ascii"))
    for path in (artifact, sidecar, commit):
        path.replace(destination / path.name)
    print(destination / artifact.name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debug", action="store_true", help="Check packaging with a debug build")
    parser.add_argument("--offline", action="store_true", help="Use only cached Cargo dependencies")
    parser.add_argument("--mac-smoke", action="store_true", help="Run an offline chat from the mounted DMG")
    parser.add_argument("--history", type=Path,
                        help="Extend --mac-smoke with approval recovery and the native history fixture")
    parser.add_argument("--identity", help="Developer ID Application signing identity")
    parser.add_argument("--notary-profile", help="Submit the signed DMG to Apple using this Keychain profile")
    parser.add_argument("--browser-engine-dir", type=Path,
                        help="Bundle an extracted browser-engine directory into the package")
    args = parser.parse_args()
    mac = platform.system() == "Darwin"
    require(mac or platform.system() == "Linux", "Run on an Apple silicon Mac or Ubuntu amd64")
    require(mac or not args.mac_smoke, "The DMG smoke test requires macOS")
    require(args.history is None or (args.mac_smoke and args.history.is_file()),
            "Use --history with --mac-smoke and a generated history fixture")
    if args.identity is not None or args.notary_profile is not None:
        require(mac and not args.debug and args.identity and args.notary_profile
                and args.identity.startswith("Developer ID Application: "),
                "Signing requires a release build, a Developer ID Application identity and a notary profile")
    revision = run("git", "rev-parse", "HEAD")
    if not args.debug:
        require(not run("git", "status", "--porcelain"), "Build release previews from a clean checkout")
    else:
        revision += "-debug"
    binary, version = build(mac, args.debug, args.offline)
    target = "macos-arm64.dmg" if mac else "linux-amd64.deb"
    folder = "debug" if args.debug else ("notarized" if args.identity else "preview")
    destination = ROOT / "target/dist" / folder
    destination.mkdir(parents=True, exist_ok=True)
    os.umask(0o022)
    with tempfile.TemporaryDirectory(dir=destination) as temp:
        work = Path(temp)
        artifact = work / f"optimal-{version}-{target}"
        if mac:
            build_dmg(work, binary, version, artifact, args.identity, args.notary_profile,
                      args.mac_smoke, args.history, args.browser_engine_dir)
        else:
            build_deb(work, binary, version, artifact, args.browser_engine_dir)
        finalize(artifact, destination, revision)
        if mac:
            report = destination / "macos-qualification.json"
            if args.history is not None:
                (work / report.name).replace(report)
            else:
                report.unlink(missing_ok=True)


if __name__ == "__main__":
    main()
