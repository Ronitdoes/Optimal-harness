import gzip
import hashlib
import json
from pathlib import Path, PurePosixPath
import unittest


ASSETS = Path(__file__).resolve().parents[1] / "crates/runtime/assets"


class ComputerUseAssets(unittest.TestCase):
    def test_bundled_cua_drivers(self):
        self.check_assets(ASSETS / "cua-driver", {
            "windows-amd64": ("cua-driver.exe", 0x8664),
            "windows-arm64": ("cua-driver.exe", 0xAA64),
            "linux-amd64": ("cua-driver", 62),
            "linux-arm64": ("cua-driver", 183),
            "macos": ("cua-driver", None),
        })

    def test_native_payloads_match_their_manifests_and_targets(self):
        targets = {
            "windows-amd64": ("open-computer-use.exe", 0x8664),
            "windows-arm64": ("open-computer-use.exe", 0xAA64),
            "linux-amd64": ("open-computer-use", 62),
            "linux-arm64": ("open-computer-use", 183),
            "macos": ("Open Computer Use.app/Contents/MacOS/OpenComputerUse", None),
        }
        self.check_assets(ASSETS / "open-computer-use", targets)

    def check_assets(self, folder, targets):
        for target, (program, machine) in targets.items():
            with self.subTest(target=target), gzip.open(folder / f"{target}.gz") as stream:
                files = json.loads((folder / f"{target}.json").read_bytes())
                self.assertLessEqual(sum(f["bytes"] for f in files), 64 * 1024 * 1024)
                paths = set()
                for entry in files:
                    name = entry["path"]
                    self.assertFalse(PurePosixPath(name).is_absolute())
                    self.assertNotIn("..", PurePosixPath(name).parts)
                    self.assertNotIn(name, paths)
                    paths.add(name)
                    data = stream.read(entry["bytes"])
                    self.assertEqual(len(data), entry["bytes"])
                    self.assertEqual(hashlib.sha256(data).hexdigest(), entry["sha256"])
                    if name != program:
                        continue
                    self.assertTrue(entry["executable"])
                    if target.startswith("windows"):
                        self.assertEqual(data[:2], b"MZ")
                        pe = int.from_bytes(data[60:64], "little")
                        self.assertEqual(data[pe:pe + 4], b"PE\0\0")
                        self.assertEqual(int.from_bytes(data[pe + 4:pe + 6], "little"), machine)
                    elif target.startswith("linux"):
                        self.assertEqual(data[:4], b"\x7fELF")
                        self.assertEqual(int.from_bytes(data[18:20], "little"), machine)
                    else:
                        self.assertEqual(data[:4], b"\xca\xfe\xba\xbe")
                        self.assertEqual(int.from_bytes(data[4:8], "big"), 2)
                        self.assertEqual({int.from_bytes(data[i:i + 4], "big") for i in (8, 28)},
                                         {0x01000007, 0x0100000C})
                self.assertIn(program, paths)
                self.assertEqual(stream.read(1), b"")
