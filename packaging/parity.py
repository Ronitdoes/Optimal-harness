"""Verify the feature contract of the compiled desktop and compare native reports."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib


READ = {"list_files", "read_file", "git_diff", "git_status", "search"}
EDIT = READ | {"write_file", "delete_file", "edit_file", "propose_edit", "delete_directory", "batch_file_ops"}
SHELL = EDIT | {"execute_command", "read_command_output", "http_request", "bg_process", "wait_for"}
DEFAULT = "Ask before edits and commands"
MODES = {"Read only": READ, "Ask before edits": EDIT, DEFAULT: SHELL, "Full control": SHELL}
SYSTEMS = {"win32": "windows", "darwin": "macos", "linux": "linux"}
SUFFIXES = {"windows": "windows-x64-setup.exe", "linux": "linux-amd64.deb", "macos": "macos-arm64.dmg"}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def validate(report):
    expected = tomllib.loads((Path(__file__).resolve().parents[1] / "Cargo.toml").read_text("utf8"))
    require(report["version"] == expected["workspace"]["package"]["version"], "Wrong binary version")
    require(report["default"] == DEFAULT, "Different default permissions")
    require(report["offline_checks"] == "passed", "Missing offline checks")
    require(set(report["permissions"]) == MODES.keys(), "Different permission menus")
    for mode, tools in MODES.items():
        actual = report["permissions"][mode]
        require(set(actual) == tools and len(actual) == len(tools), f"Tool mismatch in {mode}: {actual}")


def probe(binary):
    output = subprocess.check_output([binary, "--parity-smoke"], text=True, timeout=100)
    report = json.loads(output.strip().splitlines()[-1])
    validate(report)
    return report


def qualify_windows(binary):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        def launch(*args):
            subprocess.run([binary, *args], check=True, timeout=120)
        launch("--data-dir", root / "profile", "--service-smoke")
        launch("--backup-conversations", root / "backup.sqlite", "--data-dir", root / "profile")
        launch("--restore-conversations", root / "backup.sqlite", "--data-dir", root / "restored")
        require((root / "restored/sessions.sqlite").stat().st_size, "Missing history")
        project = root / "project"
        project.mkdir()
        launch("--data-dir", root / "approval", "--prepare-approval-smoke", project)
        require(not (project / "optimal-demo.txt").exists(), "Premature edit")
        launch("--data-dir", root / "approval", "--approval-smoke")
    return probe(binary)


def record(folder, binary):
    system = SYSTEMS[sys.platform]
    if system == "windows":
        report = qualify_windows(binary)
    else:
        native = json.loads((folder / f"{system}-qualification.json").read_text())
        require(native["command_cancellation"] == "passed", "Incomplete command cleanup")
        require(native["backup_restore"] == "passed", "History check failed")
        require({"offline", "long_history", "pending_approval", "restored_approval"} <= native["checks"].keys(),
                "Incomplete native app checks")
        report = native["parity"]
    validate(report)
    package = folder / f"optimal-{report['version']}-{SUFFIXES[system]}"
    checksum, name = Path(str(package) + ".sha256").read_text().split()
    with package.open("rb") as stream:
        require(name == package.name and hashlib.file_digest(stream, "sha256").hexdigest() == checksum,
                "Package checksum mismatch")
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    payload = dict(platform=system, commit=commit, package=name, sha256=checksum, parity=report)
    (folder / f"{system}-parity.json").write_text(json.dumps(payload, indent=2))


def compare(folder, commit):
    reference = None
    for system, suffix in SUFFIXES.items():
        path = folder / f"{system}-parity.json"
        payload = json.loads(path.read_text())
        require(payload["platform"] == system and payload["commit"] == commit, "Wrong build or platform")
        parity = payload["parity"]
        validate(parity)
        require(payload["package"] == f"optimal-{parity['version']}-{suffix}", "Unexpected package")
        with (folder / payload["package"]).open("rb") as stream:
            require(hashlib.file_digest(stream, "sha256").hexdigest() == payload["sha256"], "Changed package")
        if reference is not None:
            require(reference == parity, "Packaged feature reports differ")
        reference = parity
    print("All three packages passed the offline parity checks.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["probe", "record", "compare"])
    parser.add_argument("path", type=Path)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--commit")
    args = parser.parse_args()
    if args.action == "probe":
        print(json.dumps(probe(args.path.resolve(strict=True)), indent=2))
    elif args.action == "record":
        record(args.path, args.binary)
    else:
        compare(args.path, args.commit)
