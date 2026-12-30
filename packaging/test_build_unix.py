import hashlib
import os
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

import build_unix as package
import qualify_unix as qualification


class PackageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="Optimal tests ")
        self.addCleanup(temp.cleanup)
        self.work = Path(temp.name)
        self.binary = self.work / "input"
        self.binary.write_bytes(b"executable fixture")

    def check_payload(self, binary, licenses):
        self.assertEqual(binary.read_bytes(), self.binary.read_bytes())
        if os.name == "posix":
            self.assertEqual(binary.stat().st_mode & 0o777, 0o755)
        for source in package.NOTICES:
            self.assertEqual((licenses / source.name).read_bytes(), source.read_bytes())

    def test_version_mapping_and_invalid_file_names(self):
        self.assertEqual(package.version_parts("0.1.8"), ("0.1.8", "0.1.8"))
        self.assertEqual(package.version_parts("1.2.3-rc.1+4"), ("1.2.3", "1.2.3~rc.1+4"))
        for version in ("0.1", "x", "1.2.3/../../other", "1.2.3\nPackage: extra"):
            with self.assertRaises(ValueError):
                package.version_parts(version)

    def test_debian_staging_and_icon(self):
        root = self.work / "root"
        desktop = package.stage_deb(root, self.binary)
        self.check_payload(root / "usr/bin/optimal-desktop", root / "usr/share/doc/optimal-desktop")
        self.assertEqual(desktop.stem, package.APP_ID)
        text = desktop.read_text(encoding="utf-8").splitlines()
        self.assertIn("Exec=optimal-desktop", text)
        self.assertIn(f"Icon={package.APP_ID}", text)
        self.assertIn("Terminal=false", text)
        icon = root / "usr/share/icons/hicolor/scalable/apps" / f"{package.APP_ID}.svg"
        svg = ET.parse(icon).getroot()
        self.assertEqual(svg.attrib["viewBox"], "0 0 512 512")
        glyph = ET.parse(package.ROOT / "apps/desktop/assets/theta.svg")
        paths = lambda tree: [p.attrib["d"] for p in tree.findall(".//{*}path")]
        self.assertEqual(paths(svg), paths(glyph))
        self.assertNotIn("currentColor", icon.read_text(encoding="utf-8"))
        window = package.ROOT / "apps/desktop/src/app/lifecycle.rs"
        self.assertIn(f'"{package.APP_ID}"', window.read_text(encoding="utf-8"))

    def test_dependencies_require_actual_binary_analysis(self):
        deps = package.dependency_list("shlibs:Depends=libc6 (>= 2.38), libxkbcommon0 (>= 0.5)")
        self.assertIn("libc6 (>= 2.38)", deps)
        self.assertIn("libvulkan1", deps)
        self.assertIn("libwayland-cursor0", deps)
        self.assertIn("libwayland-egl1", deps)
        self.assertEqual(deps.count("libxkbcommon0"), 1)
        for incomplete in ("", "shlibs:Depends=", "shlibs:Recommends=foo"):
            with self.assertRaises(ValueError):
                package.dependency_list(incomplete)

    def test_bundle_metadata_and_notices(self):
        contents = package.stage_app(self.work / "Optimal.app", self.binary, "1.2.3-rc.1")
        info = plistlib.loads((contents / "Info.plist").read_bytes())
        self.check_payload(contents / "MacOS" / info["CFBundleExecutable"],
                           contents / "Resources/licenses")
        self.assertEqual(info["CFBundleIdentifier"], package.APP_ID)
        self.assertEqual(info["CFBundleVersion"], "1.2.3")
        self.assertEqual(info["LSMinimumSystemVersion"], "15.0")
        self.assertEqual(info["CFBundleIconFile"], "Optimal.icns")

    def test_dmg_verifies_after_stapling_and_always_detaches(self):
        for signed in (False, True):
            requested = []

            def fake_run(*args, **kwargs):
                requested.append(args)
                if args[:2] == ("xcrun", "notarytool"):
                    return '{"status":"Accepted"}'
                return ""

            identity = "Developer ID Application: Example" if signed else None
            work = self.work / str(signed)
            with patch.object(package, "run", fake_run), patch.object(Path, "symlink_to"), \
                    self.assertRaisesRegex(ValueError, "version mismatch"):
                package.build_dmg(work, self.binary, "1.2.3", work / "test.dmg", identity,
                                  "example" if signed else None)
            self.assertEqual(requested[-1][:2], ("hdiutil", "detach"))
            create_cmd = next(cmd for cmd in requested if cmd[:2] == ("hdiutil", "create"))
            self.assertIn("-size", create_cmd)
            self.assertRegex(create_cmd[create_cmd.index("-size") + 1], r"^[1-9]\d*m$")
            self.assertEqual(any(cmd[0] == "xcrun" for cmd in requested), signed)
            if signed:
                steps = [cmd[:3] for cmd in requested if cmd[0] == "xcrun"]
                self.assertEqual(steps, [("xcrun", "notarytool", "submit"),
                                         ("xcrun", "stapler", "staple"),
                                         ("xcrun", "stapler", "validate")])

    def test_dmg_size_pads_payload_and_skips_symlinks(self):
        volume = self.work / "dmg-volume"
        payload = volume / "Optimal.app" / "Contents" / "MacOS"
        payload.mkdir(parents=True)
        (payload / "optimal-desktop").write_bytes(b"x" * (40 * 1024 * 1024))
        with patch.object(Path, "is_symlink", autospec=True,
                          side_effect=lambda path: path.name == "Applications"):
            (volume / "Applications").write_bytes(b"x" * 1024)
            self.assertEqual(package.dmg_size_mb(volume), 144)
        empty = self.work / "empty-volume"
        empty.mkdir()
        self.assertEqual(package.dmg_size_mb(empty), 64)

    def test_digest_covers_final_bytes(self):
        dest = self.work / "dist"
        dest.mkdir()
        package.finalize(self.binary, dest, "1234567")
        self.assertEqual((dest / "input.commit").read_bytes(), b"1234567\n")
        checksum = hashlib.sha256((dest / "input").read_bytes()).hexdigest()
        self.assertEqual((dest / "input.sha256").read_bytes(), f"{checksum}  input\n".encode())

    def test_mounted_app_qualification_failure_detaches_and_fails_the_build(self):
        history = self.work / "test history.sqlite"
        history.touch()
        with patch.object(package, "run") as run, patch.object(package, "verify_version"), \
                patch.object(Path, "symlink_to"), patch.object(package.subprocess, "run",
                side_effect=TimeoutError("qualification")) as launch, \
                self.assertRaisesRegex(TimeoutError, "qualification"):
            package.build_dmg(self.work, self.binary, "1.2.3", self.work / "preview.dmg",
                              None, None, smoke=True, history=history)
        mount = self.work / "mounted"
        run.assert_called_with("hdiutil", "detach", mount)
        self.assertEqual(launch.call_args.args[0][-3:], [
            mount / "Optimal.app/Contents/MacOS" / package.BIN, history.resolve(),
            self.work / "macos-qualification.json",
        ])

    def test_rejects_edit_before_approval(self):
        def launch(binary, profile, mode):
            project = profile / "Approval project"
            project.mkdir(parents=True)
            (project / "optimal-demo.txt").touch()

        with patch.object(qualification, "launch", launch), self.assertRaisesRegex(
                RuntimeError, "before approval"):
            qualification.approvals(self.binary, self.work)

    def test_rejects_duplicate_commit_even_when_contents_match(self):
        def launch(binary, profile, mode):
            project = profile / "Approval project"
            if mode == "--prepare-approval-smoke":
                project.mkdir(parents=True)
                return
            (project / "optimal-demo.txt").write_bytes(b"Written by the Optimal offline fixture.\n")
            for suffix in ("first", "second"):
                recovery = project / f".optimal-recovery-{suffix}"
                recovery.mkdir()
                (recovery / "committed").touch()

        with patch.object(qualification, "launch", launch), self.assertRaisesRegex(
                RuntimeError, "one committed edit"):
            qualification.approvals(self.binary, self.work)
