import copy
import hashlib
import json
from pathlib import Path
import tempfile
import tomllib
import unittest

import parity


class PackageContract(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.folder = Path(directory.name)
        cargo = Path(parity.__file__).resolve().parents[1] / "Cargo.toml"
        version = tomllib.loads(cargo.read_text())["workspace"]["package"]["version"]
        self.report = dict(version=version, default=parity.DEFAULT, offline_checks="passed",
                           permissions={m: sorted(t) for m, t in parity.MODES.items()})
        for system, suffix in parity.SUFFIXES.items():
            package = f"optimal-{version}-{suffix}"
            data = system.encode()
            (self.folder / package).write_bytes(data)
            (self.folder / f"{system}-parity.json").write_text(json.dumps(dict(
                parity=self.report, commit="current", package=package, platform=system,
                sha256=hashlib.sha256(data).hexdigest())))

    def test_requires_all_native_packages_and_matching_revision(self):
        parity.compare(self.folder, "current")
        with self.assertRaises(ValueError):
            parity.compare(self.folder, "other")
        (self.folder / "macos-parity.json").unlink()
        with self.assertRaises(FileNotFoundError):
            parity.compare(self.folder, "current")

    def test_rejects_changed_payload_and_dropped_capability(self):
        next(self.folder.glob("*.exe")).write_bytes(b"changed")
        with self.assertRaises(ValueError):
            parity.compare(self.folder, "current")
        report = copy.deepcopy(self.report)
        report["permissions"][parity.DEFAULT].remove("bg_process")
        with self.assertRaises(ValueError):
            parity.validate(report)
        with self.assertRaises(ValueError):
            parity.validate(dict(self.report, offline_checks="skipped"))
