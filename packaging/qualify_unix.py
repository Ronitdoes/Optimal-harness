"""Exercise the packaged desktop on a native graphical session, using only disposable data."""

import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shlex
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time

from parity import probe


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def launch(binary, profile, mode):
    # A file avoids pipe backpressure during the long-history test. wait4
    # records individual process peaks without including previous launches.
    started = time.monotonic()
    with tempfile.TemporaryFile() as log, subprocess.Popen(
        [binary, "--data-dir", profile, mode], stdout=log, stderr=subprocess.STDOUT,
        env={**os.environ, "OPTIMAL_BENCH_TRACE": "1"},
    ) as child:
        while True:
            pid, status, usage = os.wait4(child.pid, os.WNOHANG)
            if pid:
                child.returncode = os.waitstatus_to_exitcode(status)
                break
            if time.monotonic() - started > 90:
                child.kill()
                child.wait()
                log.seek(0)
                raise TimeoutError(f"{mode} timed out\n{log.read().decode(errors='replace')}")
            time.sleep(0.02)
        log.seek(0)
        output = log.read().decode(errors="replace")
    print(output, end="", flush=True)
    require(child.returncode == 0 and "PASS: " in output, f"{mode} failed ({child.returncode})")
    frame = re.search(r"OPTIMAL_BENCH first_frame_ms=([0-9.]+)", output)
    require(frame, f"{mode} did not render a frame")
    return {
        "first_frame_ms": float(frame.group(1)),
        "elapsed_ms": round((time.monotonic() - started) * 1000),
        "peak_rss_bytes": usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024),
    }


def read_only(path):
    return closing(sqlite3.connect(path.resolve(strict=True).as_uri() + "?mode=ro", uri=True))


def file_digest(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def history_digest(db):
    digest = hashlib.sha256()
    for event in db.execute("SELECT * FROM events ORDER BY id"):
        digest.update(json.dumps(event).encode())
    return digest.hexdigest()


def restore_history(binary, root, history):
    original = root / "Before upgrade"
    original.mkdir(mode=0o700)
    snapshot = root / "Conversation backup.sqlite"
    restored = root / "Restored profile"
    backup = [binary, "--backup-conversations", snapshot, "--data-dir", original]
    restore = [binary, "--restore-conversations", snapshot, "--data-dir", restored]
    with read_only(history) as source, closing(sqlite3.connect(original / "sessions.sqlite")) as db:
        source.backup(db)
        # Make the last committed change visible only in the WAL during backup.
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("PRAGMA wal_autocheckpoint=0")
        db.execute("UPDATE desktop_sessions SET config=json_set(config,'$.allow_write',json('true'))")
        db.commit()
        expected = history_digest(db)
        subprocess.run(backup, check=True, timeout=60)
        with read_only(snapshot) as saved:
            require(saved.execute("SELECT json_extract(config,'$.allow_write') FROM desktop_sessions")
                    .fetchall() == [(1,)], "The snapshot missed committed WAL data")
    before = file_digest(snapshot)
    subprocess.run(restore, check=True, timeout=60)
    database = restored / "sessions.sqlite"
    require(restored.stat().st_mode & 0o777 == 0o700 and database.stat().st_mode & 0o777 == 0o600,
            "Restored profile must be private")
    for command in (backup, restore):
        refused = subprocess.run(command, capture_output=True, timeout=60)
        require(refused.returncode > 0, "Reusing an existing destination should fail")
    require(file_digest(snapshot) == before, "The snapshot changed during restore")
    with read_only(database) as db:
        require(history_digest(db) == expected, "Restoring changed the saved conversation")
        grants = db.execute("SELECT config FROM desktop_sessions").fetchone()
        settings = json.loads(grants[0])
        require(all(settings.get(k) is False for k in ("allow_write", "allow_shell", "full_control")),
                "Restored profile retained editing or command permissions")
    print("PASS: restored committed history into a new read-only project profile.", flush=True)
    return restored


def approvals(binary, root):
    profile = root / "approval"
    project = profile / "Approval project"
    target = project / "optimal-demo.txt"
    prepared = launch(binary, profile, "--prepare-approval-smoke")
    require(project.is_dir() and not target.exists(), "The edit ran before approval")
    restored = launch(binary, profile, "--approval-smoke")
    require(target.read_bytes() == b"Written by the Optimal offline fixture.\n", "Wrong demo edit")
    records = list(project.glob(".optimal-recovery-*/committed"))
    require(len(records) == 1 and not list(project.glob(".optimal-stage-*")),
            "Expected one committed edit and no pending publication")
    with read_only(profile / "sessions.sqlite") as db:
        events = dict(db.execute("SELECT kind, COUNT(*) FROM events GROUP BY kind"))
        for kind in ("approval_pending", "approval_resolved", "run_resumed", "dispatch_claimed",
                     "dispatch_started", "tool_recorded", "run_summary", "run_finished"):
            require(events.get(kind) == 1, f"Expected exactly one {kind} event")
        require(db.execute("SELECT status FROM runs").fetchall() == [("completed",)],
                "The restored run did not complete")
    return {"pending_approval": prepared, "restored_approval": restored}


def command_cancel(binary, root):
    import fcntl

    # Use the same socket contract as the desktop. The detached process
    # redirects all three streams, so closing pipes alone cannot stop it.
    work = root / "command with spaces"
    work.mkdir()
    lease = os.open(work, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(lease, fcntl.LOCK_EX)
        parent, peer = socket.socketpair()
        with parent, peer:
            worker = subprocess.Popen(
                [binary, "--optimal-command-supervisor"], cwd=work,
                stdin=peer, stdout=subprocess.DEVNULL, stderr=lease,
                env={"PATH": "/usr/bin:/bin", "OPTIMAL_TEST_SECRET": "fixture"},
            )
            peer.close()
            try:
                parent.settimeout(8)
                # macOS has no setsid command. Use the same fixture on both systems.
                fixture = ("import os,time; os.setsid(); "
                           "open('pid','w').write(str(os.getpid())); time.sleep(15)")
                script = ('printf "%s" "${OPTIMAL_TEST_SECRET-filtered}"; '
                          f'{shlex.quote(sys.executable)} -c {shlex.quote(fixture)} '
                          '</dev/null >/dev/null 2>&1 & wait')
                parent.sendall((json.dumps({"command": script, "timeout_seconds": 10}) + "\n").encode())
                ready = work / "pid"
                end = time.monotonic() + 6
                while not ready.exists() or not ready.stat().st_size:
                    require(time.monotonic() < end and worker.poll() is None, "Detached child did not start")
                    time.sleep(0.02)
                pid = int(ready.read_text())
                parent.shutdown(socket.SHUT_WR)
                with parent.makefile("rb") as response:
                    outcome = json.load(response)
                require(worker.wait(timeout=5) == 0, "Command supervisor failed")
                require(outcome["status"] == "interrupted", "Expected cancellation")
                require(outcome["result"]["stdout"] == "filtered", "Test secret reached command")
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    pass
                else:
                    raise RuntimeError("Detached child survived cancellation")
            finally:
                if worker.poll() is None:
                    parent.close()
                    try:
                        worker.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        worker.kill()
                        worker.wait()
    finally:
        os.close(lease)
    print("PASS: supervisor cancelled a detached job and filtered the test secret.")


def qualify(binary, history, report):
    binary = binary.resolve(strict=True)
    version = subprocess.check_output([binary, "--version"], text=True, timeout=15).strip()
    require(version.startswith("optimal-desktop "), "Unexpected executable")
    digest = file_digest(binary)
    with tempfile.TemporaryDirectory(prefix="optimal-qualification-") as directory:
        root = Path(directory).resolve()
        results = {"offline": launch(binary, root / "conversation", "--service-smoke")}
        results.update(approvals(binary, root))
        profile = restore_history(binary, root, history)
        results["long_history"] = launch(binary, profile, "--stress-smoke")
        command_cancel(binary, root)
    data = {
        "version": version, "executable_sha256": digest,
        "backup_restore": "passed",
        "platform": platform.platform(), "architecture": platform.machine(),
        "session": "Wayland" if sys.platform == "linux" else "macOS",
        "command_cancellation": "passed",
        "parity": probe(binary),
        "checks": results,
    }
    report.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("history", type=Path)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    qualify(args.binary, args.history, args.report)
