"""Local competitive benchmarks. See docs/benchmarks-desktop-2026-12-19.md."""
import argparse
from contextlib import contextmanager, nullcontext
import ctypes
import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from pathlib import Path

from workloads import CASES, FINAL, PROMPT, Peer, fixture, verify
from report import report
from desktop_api import benchmark, exercise

ROOT = Path(__file__).resolve().parents[2]
PERF = ROOT / "target/perf"
TOOLS = PERF / "tools"
VERSIONS = {"pi": "1.6.0", "omp": "19.1.1", "opencode": "2.4.1"}
REFERENCE_COMMITS = {"pi": "90ef46ffebe0df18275bbd49ef030e4972193776",
                     "omp": "03597e34f1ac039b9d0e2cb5bc3e296e6a8c5cd5",
                     "opencode": "b0cda2010be9ee03ef2604a97f464d50b6246c8a"}
AGENTS = ["optimal", *VERSIONS]


def dump(path, obj):
    staging = path.with_suffix(path.suffix + ".tmp")
    staging.write_text(json.dumps(obj, indent=2), encoding="utf8")
    for retry in range(8):
        try:
            staging.replace(path)
            return
        except PermissionError:
            if retry == 7:
                raise
            time.sleep(0.05 * (retry + 1))


@contextmanager
def suite_lock():
    import msvcrt
    PERF.mkdir(parents=True, exist_ok=True)
    with (PERF / "suite.lock").open("a+b") as lock:
        lock.seek(0)
        try:
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError as error:
            raise RuntimeError("Another Optimal benchmark suite is running") from error
        yield


def freeze(source):
    digest = hashlib.sha256(source.read_bytes()).hexdigest()
    path = PERF / "artifacts" / digest / "optimal-desktop.exe"
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        with source.open("rb") as src, path.open("xb") as dst:
            shutil.copyfileobj(src, dst)
    if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise ValueError("Executable changed while taking snapshot")
    path.chmod(0o444)
    return path


def command(agent, binary):
    if agent == "optimal":
        return [str(binary.resolve())]
    if agent == "pi":
        pi = Path("@earendil-works/pi-coding-agent/dist/bundle/cli.js")
        local = TOOLS / "node_modules" / pi
        if not local.exists():
            local = Path.home() / ".pi/agent/install/releases/1.6.0/node_modules" / pi
        return [shutil.which("node"), str(local)]
    return [str(TOOLS / ("omp.exe" if agent == "omp" else "node_modules/@opencode/cli-windows-x64/bin/opencode.exe"))]


def environment(home):
    home.mkdir(exist_ok=True)
    env = {k: v for k, v in os.environ.items() if k.upper() in {
        "PATH", "PATHEXT", "SYSTEMROOT", "WINDIR", "COMSPEC", "PROGRAMFILES",
        "PROGRAMFILES(X86)", "PROGRAMDATA", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE"}}
    for name in ("USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                 "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "TEMP", "TMP"):
        env[name] = str(home)
    env.update(PI_CODING_AGENT_DIR=str(home), PI_SKIP_VERSION_CHECK="1", PI_EDIT_VARIANT="replace",
               OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1",
               OPENCODE_DISABLE_DEFAULT_PLUGINS="1", OPENCODE_DISABLE_CLAUDE_CODE="1",
               BENCH_KEY="fixture", NO_COLOR="1", GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0")
    return env


def configure(agent, env, home, db, url, case):
    changes = case in ("fix", "refactor")
    if agent == "optimal":
        config = home / "providers.json"
        dump(config, {"providers": {"bench": {"env": ["BENCH_KEY"], "settings": {"baseURL": url},
             "models": {"fixture": {"toolCall": True, "limit": {"context": 128000, "output": 8192}}}}}})
        env["OPTIMAL_PROVIDERS_FILE"] = str(config)
        return []
    if agent == "opencode":
        env["OPENCODE_CONFIG_CONTENT"] = json.dumps({
            "enabled_providers": ["bench"], "autoupdate": False, "snapshot": False,
            "permissions": [
                {"action": "execute", "resource": "*", "effect": "deny"},
                {"action": "edit", "resource": "*", "effect": "allow" if changes else "deny"},
                {"action": "shell", "resource": "*", "effect": "allow" if case == "git" else "deny"}],
            "provider": {"bench": {"npm": "@ai-sdk/openai-compatible", "name": "bench",
                "options": {"baseURL": url, "apiKey": "fixture"},
                "models": {"fixture": {"name": "fixture", "limit": {"context": 128000, "output": 8192}}}}}})
        return ["run", "--model", "bench/fixture", PROMPT]
    dump(home / ("models.yml" if agent == "omp" else "models.json"), {"providers": {"bench": {
        "baseUrl": url, "api": "openai-completions", "apiKey": "fixture",
        "models": [{"id": "fixture", "name": "fixture", "contextWindow": 128000, "maxTokens": 8192}]}}})
    flags = ["--no-tools", "--offline", "--auto-approve"] if agent == "omp" else ["--no-extensions"]
    tools = ["read", "grep"] + (["ls"] if agent == "pi" else [])
    if changes:
        tools.append("edit")
    if case == "git":
        tools.append("bash")
    return ["-p", "--no-session", "--model", "bench/fixture", *flags, "--tools", ",".join(tools), PROMPT]


def peak_rss(proc):
    class Counters(ctypes.Structure):
        _fields_ = [("cb", ctypes.c_ulong), ("faults", ctypes.c_ulong),
                    ("peak", ctypes.c_size_t), ("other", ctypes.c_size_t * 7)]
    info = Counters()
    info.cb = ctypes.sizeof(info)
    if not ctypes.windll.psapi.GetProcessMemoryInfo(ctypes.c_void_p(int(proc._handle)), ctypes.byref(info), info.cb):
        raise ctypes.WinError()
    return info.peak


class TrialJob:
    """Keep background helpers from retaining a trial's files and stdout."""
    def __init__(self):
        self.kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self.kernel.CreateJobObjectW.restype = ctypes.c_void_p
        self.handle = ctypes.c_void_p(self.kernel.CreateJobObjectW(None, None))
        if not self.handle.value:
            raise ctypes.WinError(ctypes.get_last_error())

    def attach(self, proc):
        if not self.kernel.AssignProcessToJobObject(self.handle, ctypes.c_void_p(int(proc._handle))):
            raise ctypes.WinError(ctypes.get_last_error())

    def close(self):
        if self.handle.value:
            self.kernel.TerminateJobObject(self.handle, 1)
            self.kernel.CloseHandle(self.handle)
            self.handle = ctypes.c_void_p()


def interrupt(proc):
    # This helper joins only the new hidden console allocated for this trial.
    subprocess.run([sys.executable, "-c", """
import ctypes, sys
kernel = ctypes.windll.kernel32
kernel.FreeConsole()
if not kernel.AttachConsole(int(sys.argv[1])): raise ctypes.WinError()
if not kernel.SetConsoleCtrlHandler(None, True): raise ctypes.WinError()
if not kernel.GenerateConsoleCtrlEvent(0, 0): raise ctypes.WinError()
""", str(proc.pid)], check=True, timeout=5)


def trial(agent, case, binary, home, temp, large, timeout, stream_tail_ms=0, *, prepared_root=None,
          polling=False, profile=False, service=None, tuning=None):
    env = environment(home)
    root = prepared_root
    if root is None:
        root = temp / "repo"
        fixture(root, case, large, env)
    db = temp / "session.sqlite"
    cmd = command(agent, binary)
    if profile:
        env["OPTIMAL_PROFILE"] = "1"
    if tuning:
        env.update(tuning)
    with (nullcontext(service.peer) if service else Peer(agent, case, stream_tail_ms)) as peer:
        if service:
            peer.reset(agent, case, stream_tail_ms)
            # A fresh 50k-file fixture plus the other host's turn can exceed
            # the 60 s pipe idle timeout. Reconnect on the next request rather
            # than retrying an operation whose delivery is uncertain.
            if time.perf_counter() - getattr(service, "last_trial_end", float("inf")) > 50:
                service.api.close()
        peer.large = large
        args = configure(agent, env, home, db, f"http://127.0.0.1:{peer.server_port}/v1", case)
        # A failed snapshot must not leave a listener running on the shared peer.
        prior = service.api.call(type="profile") if profile and service else {}
        server = threading.Thread(target=peer.serve_forever, args=(0.02,), daemon=True)
        server.start()
        output, first, approved = [], [], set()

        def consume(stream):
            for line in stream:
                if FINAL.encode() in line:
                    first.append(time.perf_counter())
                output.append(line.decode("utf8", "replace"))
        flags = subprocess.CREATE_NEW_CONSOLE if case == "cancel" else 0
        startup = subprocess.STARTUPINFO()
        startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        job = TrialJob()
        start = time.perf_counter()
        try:
            if agent == "optimal":
                with (nullcontext(service.api) if service else benchmark(binary, env, root)) as api:
                    if profile:
                        ready = time.perf_counter()
                    when, cancelled, approved = exercise(api, peer, root, case, PROMPT, FINAL,
                                                         start + timeout, polling=polling)
                    if when:
                        first.append(when)
                    if profile:
                        output.append("OPTIMAL_PROFILE " + json.dumps(api.call(type="profile")))
                    peak = peak_rss(api.process)
                    if profile:
                        before_close = time.perf_counter()
                end = time.perf_counter()
                if service:
                    service.last_trial_end = end
            else:
                with subprocess.Popen(cmd + args, env=env, cwd=root, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, creationflags=flags,
                                  startupinfo=startup) as proc:
                    reader = threading.Thread(target=consume, args=(proc.stdout,), daemon=True)
                    cancelled = None
                    try:
                        job.attach(proc)
                        reader.start()
                        while proc.poll() is None:
                            if peer.error or time.perf_counter() - start > timeout:
                                raise ValueError(peer.error or "timeout")
                            if peer.cancel_at and not cancelled:
                                cancelled = time.perf_counter()
                                interrupt(proc)
                            try:
                                proc.wait(timeout=0.01)
                            except subprocess.TimeoutExpired:
                                pass
                    finally:
                        if proc.poll() is None:
                            proc.kill()
                            proc.wait()
                        end = time.perf_counter()
                        job.close()
                        if reader.ident is not None:
                            reader.join(timeout=2)
                    if peer.error:
                        raise ValueError(peer.error)
                    if case == "cancel":
                        if not cancelled or first or proc.returncode in (3221225786, -1073741510) or any(
                                "shutdown did not finish" in line for line in output):
                            raise ValueError("no confirmed cooperative cancellation")
                    elif proc.returncode or not first or peer.round != len(peer.steps) + 1:
                        raise ValueError(f"exit {proc.returncode} after {peer.round} turns")
                    peak = peak_rss(proc)
        except Exception as exc:
            raise RuntimeError(f"{exc} {''.join(output)[-850:]}") from exc
        finally:
            job.close()
            peer.shutdown()
    verify(root, case)
    ms = lambda seconds: round(seconds * 1000, 3)
    metrics = {}
    if profile:
        line, = (line for line in output if line.startswith("OPTIMAL_PROFILE "))
        snapshot = json.loads(line.split(" ", 1)[1])
        metrics["profile"] = {k: v - prior.get(k, 0) for k, v in snapshot.items()}
        if not service:
            metrics.update(host_ready_ms=ms(ready - start), shutdown_ms=ms(end - before_close))
        metrics["task_setup_ms"] = ms(peer.first - ready)
    return {**metrics, "total_ms": ms(end - start), "startup_ms": ms(peer.first - start),
            "first_response_ms": ms(min(first) - start) if first else None,
            "warm_ms": ms(end - peer.first), "tool_round_ms": peer.gaps,
            "auxiliary_requests": peer.auxiliary,
            "cancel_ms": ms(end - cancelled) if cancelled else None, "peak_bytes": peak,
            "request_bytes": peer.request_bytes, "approvals": len(approved)}


def metadata(agents, binary, tmp):
    def git(directory, *args):
        return subprocess.check_output(["git", "-C", str(directory), *args], text=True).strip()
    builds = {}
    for agent in agents:
        ref = ROOT if agent == "optimal" else ROOT / "references" / agent
        cmd = command(agent, binary)
        if agent == "optimal":
            manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf8"))
            version = manifest["workspace"]["package"]["version"]
        else:
            version = subprocess.check_output(cmd + ["--version"], cwd=tmp, env=environment(tmp / agent),
                                              text=True, timeout=30).strip()
        if agent != "optimal" and VERSIONS[agent] != version.split()[-1].split("/")[-1].lstrip("v"):
            raise ValueError(f"unexpected {agent} release {version}")
        commit = git(ref, "rev-parse", "HEAD") if (ref / ".git").exists() else REFERENCE_COMMITS.get(agent)
        if agent != "optimal" and commit != REFERENCE_COMMITS[agent]:
            raise ValueError(f"{agent} reference moved. Refresh the pinned release and commit together.")
        builds[agent] = {"version": version, "commit": commit,
                         "binary_sha256": hashlib.sha256(Path(cmd[-1]).read_bytes()).hexdigest()}
    return {"builds": builds, "cpu": platform.processor(), "cores": os.cpu_count(),
            "started_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "release_binary": binary.resolve() == (ROOT / "target/release/optimal-desktop.exe").resolve(),
            "os": platform.platform(), "host": platform.node(), "python": platform.python_version(),
            "dirty": bool(git(ROOT, "status", "--porcelain")),
            "git": git(ROOT, "--version"),
            "node": subprocess.check_output(["node", "-v"], text=True).strip() if "pi" in agents else None}


def main():
    sys.stdout.reconfigure(errors="backslashreplace")
    p = argparse.ArgumentParser()
    p.add_argument("--agents", choices=AGENTS, nargs="+", default=AGENTS)
    p.add_argument("--cases", choices=CASES, nargs="+", default=list(CASES))
    p.add_argument("--warmups", type=int, default=3)
    p.add_argument("--runs", type=int, default=30)
    p.add_argument("--large", type=int, default=50000)
    p.add_argument("--timeout", type=int, default=600)
    p.add_argument("--stream-tail-ms", type=int, default=0)
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/optimal-desktop.exe")
    p.add_argument("--out", type=Path, default=PERF / "latest")
    p.add_argument("--baseline", type=Path)
    args = p.parse_args()
    if args.runs < 1 or args.warmups < 0 or args.large < 1 or args.timeout < 1 or args.stream_tail_ms < 0:
        p.error("invalid iteration or fixture size")
    if len(set(args.agents)) != len(args.agents) or len(set(args.cases)) != len(args.cases):
        p.error("duplicate agent or case")
    args.out.mkdir(parents=True, exist_ok=True)
    PERF.mkdir(parents=True, exist_ok=True)
    records = []
    with tempfile.TemporaryDirectory(prefix="optimal-perf-") as tmp:
        base = Path(tmp).resolve()
        data = metadata(args.agents, args.binary, base)
        if "optimal" in args.agents:
            args.binary = freeze(args.binary)
            if args.binary.parent.name != data["builds"]["optimal"]["binary_sha256"]:
                raise ValueError("Build changed during metadata collection")
        data.update(config={k: getattr(args, k) for k in ("agents", "cases", "warmups", "runs", "large", "timeout", "stream_tail_ms")},
                    samples=records)
        # Long comparisons may span hours. Clear stale rankings and publish
        # only fully verified scenarios as the sweep progresses.
        dump(args.out / "results.json", data)
        report(data, args.out, None)
        failed = set()
        for case in args.cases:
            for n in range(-args.warmups, args.runs):
                offset = (n + args.warmups) % len(args.agents)
                for agent in args.agents[offset:] + args.agents[:offset]:
                    if (case, agent) in failed:
                        continue
                    row = dict(agent=agent, case=case, iteration=n)
                    try:
                        # TemporaryDirectory also clears the read-only flag on Windows Git objects.
                        with tempfile.TemporaryDirectory(dir=base) as temp:
                            row.update(trial(agent, case, args.binary, base / agent, Path(temp),
                                             args.large, args.timeout, args.stream_tail_ms))
                    except Exception as exc:
                        row["error"] = str(exc)
                        failed.add((case, agent))
                    print(case, agent, n, row.get("error", row.get("total_ms")), flush=True)
                    records.append(row)
                    dump(args.out / "results.json", data)
            if case != args.cases[-1]:
                report(data, args.out, None)
    alerts = report(data, args.out, args.baseline)
    # Cancellation is a separate diagnostic for references with incompatible shutdown semantics.
    if any(agent == "optimal" for _, agent in failed):
        return 1
    if any(case != "cancel" for case, _ in failed):
        # Keep weekly regression checks working when a reference times out.
        return 4 if alerts else 3
    return 2 if alerts else 0


if __name__ == "__main__":
    with suite_lock():
        sys.exit(main())
