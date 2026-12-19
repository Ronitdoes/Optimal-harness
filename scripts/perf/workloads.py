"""Deterministic Windows workspaces and a scripted chat-completions peer."""
import json
import re
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# Publish shorter scenarios before constructing the large, disk-heavy fixtures.
CASES = ("parallel", "fix", "refactor", "git", "history", "cancel", "explore", "search")
# Optimal-only pairs, kept out of the cross-CLI ranking.
SEARCH_PAIRS = ("search-filename", "search-content")
PROMPT = "Complete the local fixture task. Only use the requested workspace operations."
FINAL = "BENCHMARK_COMPLETE"
GIT = "git status --porcelain=v1 && git diff --cached && git diff"
OLD, NEW = "return value - 1", "return value + 1"


def source(i):
    return f"# module_{i:02d}\ndef increment_{i:02d}(value):\n    {OLD}\n"


def path(i):
    return f"src/f{i:02d}.py"


def fixture(root, case, large, env=None):
    root.mkdir()
    (root / "src").mkdir()
    for i in range(16):
        (root / path(i)).write_bytes(source(i).encode())
    if case in ("search", "explore", *SEARCH_PAIRS):
        count = 1000 if case == "explore" else large
        (root / "tree").mkdir()
        def generate_group(start):
            folder = root / "tree" / f"group{start // 250:03d}"
            folder.mkdir()
            for i in range(start, min(count, start + 250)):
                (folder / f"item{i:05d}.txt").write_bytes(f"common_marker {i}\n".encode())
        with ThreadPoolExecutor(max_workers=4) as workers:
            list(workers.map(generate_group, range(0, count, 250)))
    if case == "git":
        def git(*args):
            subprocess.run(["git", *args], check=True, cwd=root, env=env, capture_output=True)
        git("init", "-q")
        git("config", "core.autocrlf", "false")
        git("add", "src")
        git("-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
            "-c", "commit.gpgsign=false", "commit", "-qm", "fixture")
        (root / "staged.txt").write_bytes(b"STAGED_MARK\n")
        git("add", "staged.txt")
        (root / path(1)).write_bytes(b"UNSTAGED_MARK\n")
        (root / "new.txt").write_bytes(b"untracked\n")


def verify(root, case):
    count = {"fix": 1, "refactor": 10}.get(case, 0)
    if case == "cancel" and {p.name for p in root.iterdir()} != {"src"}:
        raise ValueError("unexpected files after cancellation")
    if {p.name for p in (root / "src").iterdir()} != {f"f{i:02d}.py" for i in range(16)}:
        raise ValueError("unexpected source tree change")
    for i in range(16):
        expected = source(i).replace(OLD, NEW) if i < count else source(i)
        if case == "git" and i == 1:
            expected = "UNSTAGED_MARK\n"
        actual = (root / path(i)).read_text(encoding="utf8")
        if actual != expected:
            raise ValueError(f"wrong final contents of {path(i)}")
        if i < count:
            # Execute only the exact source validated above, outside the timer.
            scope = {}
            exec(actual, scope)
            if scope[f"increment_{i:02d}"](41) != 42:
                raise ValueError("increment test failed")


def script(case):
    reads = [("read", i) for i in range(16)]
    if case == "explore":
        return [[("list", None)], [("grep", "increment_14")], [reads[14]]]
    if case == "parallel":
        return [reads]
    if case == "search":
        return [[("grep", p)] for p in ("increment_15", "common_marker", "absent_marker")]
    if case in SEARCH_PAIRS:
        return [[(case, 15)], [(case, 15)]]
    if case in ("fix", "refactor"):
        n = 1 if case == "fix" else 10
        return [[("grep", "increment_00")], reads[:n], [("edit", i) for i in range(n)], reads[:n]]
    if case == "git":
        return [[("git", None)]]
    if case == "history":
        return [[r] for r in reads]
    return []


def operation(agent, kind, i, revisions):
    opt = agent == "optimal"
    if kind == "list":
        return ("list_files" if opt else "ls" if agent == "pi" else "read"), {"path": "."}
    if kind == "grep":
        return ("search" if opt else "grep"), {"pattern": i}
    if kind in SEARCH_PAIRS:
        mode = kind.removeprefix("search-")
        pattern = f"^{re.escape(path(i))}$" if mode == "filename" else f"increment_{i:02d}"
        return "search", {"mode": mode, "pattern": pattern}
    if kind == "read":
        return ("read_file" if opt else "read"), {"path": path(i)}
    if kind == "git":
        if opt:
            return "git_diff", {}
        if agent == "opencode":
            return "shell", {"command": "git status --porcelain=v1; git diff --cached; git diff"}
        return "bash", {"command": GIT}
    args = {"path": path(i)}
    if opt:
        args.update(old_text=OLD, new_text=NEW, revision=revisions[i])
    elif agent == "pi":
        args["edits"] = [{"oldText": OLD, "newText": NEW}]
    elif agent == "omp":
        args.update(old_string=OLD, new_string=NEW)
    else:
        args.update(oldString=OLD, newString=NEW)
    return ("edit_file" if opt else "edit"), args


def check_optimal_result(kind, query, result, large):
    if kind == "git":
        expected = {"?? new.txt", " M src/f01.py", "A  staged.txt"}
        if (sorted(result["porcelain"].splitlines()) != sorted(expected)
                or result["truncated"] or "+STAGED_MARK" not in result["staged"].splitlines()
                or "+UNSTAGED_MARK" not in result["unstaged"].splitlines()):
            raise ValueError("Incomplete Git inspection")
    elif kind == "grep":
        if query == "common_marker":
            expected = [f"tree/group{i // 250:03d}/item{i:05d}.txt:1:common_marker {i}"
                        for i in range(min(100, large))]
        elif query == "absent_marker":
            expected = []
        else:
            expected = [f"src/f{query[-2:]}.py:2:def {query}(value):"]
        capped = query == "common_marker" and large > 100
        if (result["matches"] != expected or result["truncated"] != capped
                or (capped and result.get("truncation_reason") != "match_limit")):
            raise ValueError(f"Wrong search results for {query}")


def check(kind, i, value, edited=False):
    if re.search(r'"status"\s*:\s*"(failed|denied|skipped)"', value):
        raise ValueError(f"failed {kind} {i}: {value[:300]}")
    if kind in SEARCH_PAIRS:
        result = json.loads(value)["result"]
        expected = path(i) if kind == "search-filename" else f"{path(i)}:2:def increment_{i:02d}(value):"
        if result["matches"] != [expected] or result["truncated"] is not False:
            raise ValueError(f"wrong {kind} result: {value[:240]}")
        return
    if kind == "read":
        required = [f"module_{i:02d}", f"increment_{i:02d}", NEW if edited else OLD]
    elif kind == "list":
        required = ["src", "tree"]
    elif kind == "git":
        required = ["STAGED_MARK", "UNSTAGED_MARK", "new.txt"]
    elif kind == "grep" and i == "absent_marker":
        if re.search(r'"truncated"\s*:\s*true', value) or not re.search(
                r"no (?:files|matches|results)|\b0 matches|\"matches\"\s*:\s*\[\]", value, re.I):
            raise ValueError(f"unexpected negative result: {value[:240]}")
        return
    elif kind == "grep":
        required = [i, "item" if i == "common_marker" else "f" + i[-2:] + ".py"]
    else:
        required = []
    if any(s not in value for s in required):
        raise ValueError(f"{kind} {i}: {value[:300]}")


class Peer(ThreadingHTTPServer):
    def __init__(self, agent, case, stream_tail_ms=0):
        super().__init__(("127.0.0.1", 0), Handler)
        self.reset(agent, case, stream_tail_ms)

    def reset(self, agent, case, stream_tail_ms=0):
        self.agent, self.case = agent, case
        self.large = 50000
        self.stream_tail_ms = stream_tail_ms
        self.steps = script(case)
        self.round = self.request_bytes = 0
        self.error = self.sent = self.first = self.cancel_at = None
        self.gaps, self.pending, self.expected = [], {}, {}
        self.revisions = {}
        self.auxiliary = 0

    def respond(self, data, now):
        if self.round > len(self.steps):
            raise ValueError("unexpected extra model turn")
        if self.sent:
            self.gaps.append(round((now - self.sent) * 1000, 3))
        else:
            self.first = now
        results = {m.get("tool_call_id"): m["content"] for m in data["messages"] if m["role"] == "tool"}
        for key, (kind, i) in self.pending.items():
            value = results[key]
            edited = self.case in ("fix", "refactor") and self.round == len(self.steps)
            check(kind, i, value if isinstance(value, str) else json.dumps(value), edited)
            if self.agent == "optimal" and kind in ("grep", "git"):
                result = json.loads(value) if isinstance(value, str) else value
                check_optimal_result(kind, i, result["result"], self.large)
            if kind == "read" and self.agent == "optimal":
                self.revisions[i] = json.loads(value)["result"]["revision"]
        self.pending = {}
        tools = {t["function"]["name"]: t["function"] for t in data.get("tools", [])}
        calls = []
        if self.round < len(self.steps):
            for j, (kind, i) in enumerate(self.steps[self.round]):
                key = f"call_{self.round}_{j}"
                name, args = operation(self.agent, kind, i, self.revisions)
                if name not in tools:
                    raise ValueError(f"missing {name} in {list(tools)}")
                self.pending[key] = kind, i
                self.expected[key] = {"name": name, "arguments": args, "id": key}
                calls.append({"index": j, "id": key, "type": "function",
                              "function": {"name": name, "arguments": json.dumps(args)}})
        self.round += 1
        return calls


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def handle(self):
        try:
            super().handle()
        except ConnectionResetError:
            pass

    def log_message(self, *_):
        pass

    def do_POST(self):
        peer = self.server
        try:
            size = int(self.headers.get("Content-Length", 0))
            if not 0 < size < 16_000_000 or not self.path.endswith("/chat/completions"):
                raise ValueError(f"unexpected POST {self.path} ({size} bytes)")
            raw = self.rfile.read(size)
            now = time.perf_counter()
            data = json.loads(raw)
            if data.get("model") != "fixture" or not data.get("stream"):
                raise ValueError(f"unexpected model or nonstreaming request: {data.get('model')}")
            peer.request_bytes += size
            text = str(data["messages"][-1].get("content"))
            probe = "What is 17 times 23?" in text
            title = "first message of the conversation" in text
            main = any(m["role"] == "user" and PROMPT in str(m["content"]) for m in data["messages"])
            auxiliary = title or not main
            if auxiliary:
                peer.auxiliary += 1
            calls = [] if auxiliary else peer.respond(data, now)
            def chunk(delta, finish=None):
                obj = {"id": f"chatcmpl-{peer.round}", "object": "chat.completion.chunk",
                       "created": 1700000000, "model": "fixture",
                       "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
                return "data: " + json.dumps(obj) + "\n\n"
            body = chunk({"role": "assistant"})
            answer = ("391" if probe else "Local fixture") if auxiliary else FINAL
            body += chunk({"tool_calls": calls} if calls else {"content": answer})
            terminal = chunk({}, "tool_calls" if calls else "stop") + "data: [DONE]\n\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body) + len(terminal)))
            self.end_headers()
            if not auxiliary and peer.case == "cancel":
                self.wfile.write(chunk({"role": "assistant"}).encode())
                peer.cancel_at = time.perf_counter()
                self.close_connection = True
                self.connection.settimeout(15)
                self.connection.recv(1)
                return
            if calls and peer.stream_tail_ms:
                # Complete arguments arrive before the terminal frame. Any allowed
                # preparation can overlap this pause, but no tool may commit early.
                self.wfile.write(body.encode())
                time.sleep(peer.stream_tail_ms / 1000)
                body = ""
            if not auxiliary:
                peer.sent = time.perf_counter()
            self.wfile.write((body + terminal).encode())
        except Exception as exc:
            if peer.cancel_at is None:
                peer.error = str(exc)
                self.send_error(400)
