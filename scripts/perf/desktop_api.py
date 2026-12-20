"""Current-user Optimal desktop automation client and isolated benchmark host."""
import hashlib
import hmac
import json
import os
import socket
import struct
import subprocess
import time
import uuid
from contextlib import contextmanager


def exact(pipe, size):
    data = bytearray()
    while len(data) < size:
        chunk = pipe.read(size - len(data))
        if not chunk:
            raise EOFError("Optimal closed the pipe")
        data.extend(chunk)
    return bytes(data)


def connect_endpoint(endpoint):
    if os.name == "nt":
        return open(endpoint, "r+b", buffering=0)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.connect(endpoint)
        return client.makefile("rwb", buffering=0)


def write_packet(pipe, packet):
    remaining = memoryview(packet)
    while remaining:
        count = pipe.write(remaining)
        if not count:
            raise IOError("Short automation write")
        remaining = remaining[count:]


class DesktopAPI:
    def __init__(self, pipe, key, wait_run=False, persistent=False):
        self.pipe = pipe
        self.key = bytes.fromhex(key)
        self.wait_run = wait_run
        self.persistent = persistent
        self._conn = None
        self._challenge = None
        self._seq = 0

    def close(self):
        if self._conn is not None:
            try:
                self._conn.close()
            finally:
                self._conn = None
                self._challenge = None
                self._seq = 0

    def _call_oneshot(self, body):
        with connect_endpoint(self.pipe) as pipe:
            challenge = exact(pipe, 32)
            mac = hmac.digest(self.key, challenge + body, hashlib.sha256)
            packet = struct.pack(">I", len(body)) + mac + body
            write_packet(pipe, packet)
            return json.loads(pipe.read())

    def _call_persistent(self, body):
        if self._conn is None:
            pipe = connect_endpoint(self.pipe)
            try:
                challenge = exact(pipe, 32)
            except Exception:
                pipe.close()
                raise
            self._conn = pipe
            self._challenge = challenge
            self._seq = 0
        seq = self._seq
        header = (0x80000000 | len(body)) if seq == 0 else len(body)
        mac = hmac.digest(
            self.key,
            self._challenge + struct.pack(">Q", seq) + body,
            hashlib.sha256,
        )
        packet = struct.pack(">I", header) + mac + body
        try:
            write_packet(self._conn, packet)
        except OSError:
            self.close()
            raise
        self._seq = seq + 1
        resp_len = struct.unpack(">I", exact(self._conn, 4))[0]
        return json.loads(exact(self._conn, resp_len))

    def call(self, **request):
        body = json.dumps(request, separators=(",", ":")).encode()
        response = self._call_persistent(body) if self.persistent else self._call_oneshot(body)
        if "error" in response:
            raise RuntimeError(response["error"])
        return response["result"]


@contextmanager
def benchmark(exe, env, root):
    with subprocess.Popen([exe, "--automation-smoke"], cwd=root, env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) as proc:
        api = None
        try:
            hello = proc.stdout.readline()
            if not hello:
                raise RuntimeError("Build optimal-desktop with --features bench")
            api = DesktopAPI(**json.loads(hello))
            api.process = proc
            yield api
        finally:
            if api is not None:
                api.close()
            proc.stdin.close()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise


def exercise(api, peer, root, case, prompt, final, deadline, *, polling=False):
    session = "trial-" + uuid.uuid4().hex
    key = dict(session=session, branch="main")
    changes = case in ("fix", "refactor")
    api.call(type="configure", session=session, configuration=dict(
        provider="bench", model="fixture", workspace=str(root.resolve()),
        allow_write=changes, allow_shell=False, full_control=False, protected=[]))
    api.call(type="start", key=key, input=dict(mode="prompt", text=prompt))
    approved = set()
    cancelled = first = None
    while time.perf_counter() < deadline:
        if peer.error:
            raise RuntimeError(peer.error)
        if peer.cancel_at and not cancelled:
            cancelled = time.perf_counter()
            api.call(type="stop", key=key)
        # Older desktop builds only support polling. During cancellation the
        # signal comes from the peer, so never block on the held stream.
        waiting = api.wait_run and not polling and (case != "cancel" or cancelled is not None)
        if waiting:
            status = api.call(type="wait_run", key=key, timeout_ms=500)
            pending = status["pending"]
        else:
            pending = api.call(type="pending") if changes else []
        for entry in pending:
            if entry["session"] != session:
                continue
            call = entry["call"]
            if (not changes or entry["branch"] != key["branch"] or call["name"] != "edit_file"
                    or call != peer.expected.get(call["id"])):
                raise ValueError("Unexpected approval")
            if call["id"] not in approved:
                approved.add(call["id"])
                decision = api.call(type="resolve", id=entry["id"], decision="allow")
                if decision["id"] != entry["id"] or decision["recorded"] != "allow":
                    raise ValueError("Approval decision mismatch")
        if waiting:
            finished = not status["active"]
        else:
            entries = api.call(type="list")["entries"]
            finished = any(e["key"] == key and not e.get("active", False) for e in entries)
        if finished:
            events = api.call(type="replay", session=session)
            if any(final in json.dumps(e["payload"]) for e in events if e["kind"] == "message"):
                first = time.perf_counter()
            if case == "cancel":
                outcomes = [e["payload"] for e in events if e["kind"] == "run_finished"]
                if not cancelled or first or outcomes != ["cancelled"]:
                    raise ValueError("Cancellation was not confirmed")
            elif not first or peer.round != len(peer.steps) + 1:
                raise ValueError(f"Incomplete run after {peer.round} turns: {str(events[-1:])[-450:]}")
            if len(approved) != {"fix": 1, "refactor": 10}.get(case, 0):
                raise ValueError("Wrong approval count")
            return first, cancelled, approved
        if not waiting:
            time.sleep(.01)
    raise TimeoutError("Desktop automation timed out")

