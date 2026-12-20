import json
import http.client
import threading
import tempfile
import unittest
from pathlib import Path

from report import summarize, report
from workloads import CASES, FINAL, PROMPT, SEARCH_PAIRS, Peer, verify, fixture, check


class BenchmarkChecks(unittest.TestCase):
    def test_automation_retries_partial_writes_and_rejects_zero_progress(self):
        from desktop_api import write_packet
        from unittest.mock import Mock
        stream = Mock()
        stream.write.side_effect = [2, 3]
        write_packet(stream, b"hello")
        self.assertEqual(stream.write.call_args.args[0], b"llo")
        stream.write.side_effect = [0]
        with self.assertRaises(IOError):
            write_packet(stream, b"x")

    def test_failed_profile_snapshot_does_not_start_a_listener(self):
        from run import trial
        from types import SimpleNamespace
        from unittest.mock import Mock, patch
        with tempfile.TemporaryDirectory() as folder, patch("run.threading.Thread") as thread:
            root = Path(folder)
            peer = Mock(server_port=1234)
            api = Mock()
            api.call.side_effect = RuntimeError("no profile")
            with self.assertRaisesRegex(RuntimeError, "no profile"):
                trial("optimal", "parallel", root / "unused.exe", root / "home", root, 1, 10,
                      profile=True, service=SimpleNamespace(peer=peer, api=api))
            thread.assert_not_called()

    def test_optimal_checks_match_count_order_and_git_sections(self):
        from workloads import check_optimal_result
        hits = [f"tree/group000/item{i:05d}.txt:1:common_marker {i}" for i in range(100)]
        valid = dict(matches=hits, truncated=True, truncation_reason="match_limit")
        check_optimal_result("grep", "common_marker", valid, 50000)
        for bad in [hits[:1], hits[::-1], hits[:-1] + [hits[0]]]:
            with self.assertRaises(ValueError):
                check_optimal_result("grep", "common_marker", dict(valid, matches=bad), 50000)
        status = dict(porcelain="?? new.txt\n M src/f01.py\nA  staged.txt\n",
                      staged="+STAGED_MARK", unstaged="+UNSTAGED_MARK", truncated=False)
        check_optimal_result("git", None, status, 0)
        with self.assertRaises(ValueError):
            check_optimal_result("git", None, dict(status, staged=""), 0)

    def test_stop_requires_cancelled_outcome(self):
        from desktop_api import exercise
        from types import SimpleNamespace
        from time import perf_counter
        from unittest.mock import Mock
        peer = SimpleNamespace(error=None, cancel_at=1)
        for status in ("completed", "failed", "cancelled", None):
            events = [dict(kind="run_finished", payload=status)] if status else []
            api = SimpleNamespace(wait_run=True, call=Mock(side_effect=[
                None, None, None, dict(active=False, pending=[]), events]))
            args = api, peer, Path.cwd(), "cancel", PROMPT, FINAL, perf_counter() + 1
            if status == "cancelled":
                self.assertIsNotNone(exercise(*args)[1])
            else:
                with self.assertRaisesRegex(ValueError, "Cancellation"):
                    exercise(*args)

    def test_service_comparison_requires_matching_complete_runs_and_uses_stop_time(self):
        from overall_report import compare_services, render
        def checkpoint(build, duration):
            config = dict(mode="service", cases=["cancel"], builds={"candidate": build},
                          warmups=1, runs=1, large=50000, runner="runner")
            rows = [dict(case="cancel", iteration=i, build="candidate", total_ms=100,
                         cancel_ms=90 if i < 0 else duration, peak_bytes=100) for i in (-1, 0)]
            return dict(config=config, samples=rows)
        a, b = checkpoint("A", 15), checkpoint("B", 5)
        self.assertIn("3.00×", render(compare_services(a, b)))
        self.assertEqual(a["samples"][0]["build"], "candidate")
        b["config"]["large"] = 10
        with self.assertRaisesRegex(ValueError, "settings"):
            compare_services(a, b)
        b = checkpoint("B", 5)
        b["samples"].pop()
        with self.assertRaisesRegex(ValueError, "Incomplete"):
            compare_services(a, b)
        with self.assertRaisesRegex(ValueError, "stop duration"):
            render(checkpoint("B", None))

    def test_desktop_wait_and_poll_verify_the_same_edit(self):
        from desktop_api import exercise
        from types import SimpleNamespace
        from time import perf_counter
        from unittest.mock import Mock

        call = {"id": "c", "name": "edit_file", "arguments": {"revision": "original"}}
        peer = SimpleNamespace(error=None, cancel_at=None, round=2, steps=[1], expected={"c": call})
        for polling in (True, False):
            for decision in ("allow", "deny"):
                with self.subTest(polling=polling, decision=decision):
                    key = {}
                    resolved = False

                    def respond(type, **fields):
                        nonlocal resolved
                        if type == "configure":
                            key.update(session=fields["session"], branch="main")
                        elif type == "start":
                            self.assertEqual(fields["key"], key)
                        elif type in ("wait_run", "pending"):
                            entries = [] if resolved else [dict(key, id=7, call=call)]
                            return entries if polling else dict(active=not resolved, pending=entries)
                        elif type == "resolve":
                            self.assertFalse(resolved)
                            self.assertEqual(fields, dict(id=7, decision="allow"))
                            resolved = True
                            return dict(id=7, recorded=decision)
                        elif type == "list":
                            return {"entries": [dict(key=key, active=not resolved)]}
                        elif type == "replay":
                            return [dict(kind="message", payload=FINAL)]
                        else:
                            self.fail(type)

                    api = SimpleNamespace(wait_run=True, call=Mock(side_effect=respond))
                    args = (api, peer, Path.cwd(), "fix", PROMPT, FINAL, perf_counter() + 3)
                    if decision == "deny":
                        with self.assertRaisesRegex(ValueError, "decision mismatch"):
                            exercise(*args, polling=polling)
                    else:
                        self.assertEqual(exercise(*args, polling=polling)[2], {"c"})
                    calls = [item.kwargs["type"] for item in api.call.call_args_list]
                    self.assertEqual("wait_run" in calls, not polling)
                    self.assertEqual("pending" in calls, polling)

    def test_checkpoint_renderer_recomputes_and_checks_verification(self):
        from overall_report import render
        config = dict(mode="cold", cases=["fix"], builds={"baseline":"A","candidate":"B"},
                      warmups=0, runs=1, large=50000, runner="runner")
        rows = [dict(case="fix", iteration=0, build=b, total_ms=t, peak_bytes=100, approvals=1)
                for b,t in [("baseline", 3), ("candidate", 2)]]
        data = dict(config=config, samples=rows)
        self.assertIn("1.50×", render(data))
        self.assertIn("In progress", render(dict(config=config, samples=rows[:1])))
        with self.assertRaises(ValueError):
            render(dict(data, summary={"speedup":10}))
        with self.assertRaises(ValueError):
            render(dict(config=config, samples=rows[::-1]))
        rows[1]["approvals"] = 0
        with self.assertRaises(ValueError):
            render(data)

    def test_provider_summary_never_includes_payloads(self):
        import provider_report
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "stderr.txt"
            log.write_text('private text\nOPTIMAL_PROFILE {"MODEL_NS":45,"input":"private"}\n')
            report = provider_report.summarize([log])
            self.assertNotIn("private", json.dumps(report))
            self.assertEqual(report["metrics"]["MODEL_NS"]["median"], 45)

    def test_paired_score_requires_all_seven_and_excludes_warmups(self):
        import overall
        config = dict(cases=overall.CORE, builds=["baseline", "candidate"], warmups=1, runs=2)
        rows = [dict(case=c, build=b, iteration=i, peak_bytes=100,
                     total_ms=10000 if i == -1 else 100 if b == "baseline" else 10)
                for c in overall.CORE for i in (-1, 0, 1) for b in config["builds"]]
        self.assertNotIn("speedup", overall.summarize(config, rows[:-1]))
        self.assertNotIn("speedup", overall.summarize(config, rows + [rows[0]]))
        self.assertAlmostEqual(overall.summarize(config, rows)["speedup"], 10)
        rows[-1]["peak_bytes"] = 150
        self.assertIn(["search", "peak_bytes", "median"], overall.summarize(config, rows)["recheck"])

    def test_service_peer_clears_prior_request_state(self):
        with Peer("optimal", "parallel") as peer:
            peer.expected["old"] = {}
            peer.round = peer.request_bytes = 10
            peer.reset("optimal", "fix")
            self.assertEqual((peer.round, peer.request_bytes, peer.expected), (0, 0, {}))
            self.assertEqual(len(peer.steps), 4)

    def test_paired_service_uses_distinct_hosts_and_alternates_order(self):
        import overall
        from contextlib import nullcontext
        from unittest.mock import patch
        from overall_report import render
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            path = root / "checkpoint.json"
            calls = []
            def sample(agent, case, exe, home, *args, service, **kwargs):
                self.assertEqual(home, service)
                calls.append((exe.read_text(), home))
                return dict(total_ms=5, peak_bytes=100)
            argv = ["overall", "--mode", "service-paired", "--cases", "parallel",
                    "--runs", "2", "--warmups", "0", "--out", str(path),
                    "--baseline", str(root / "before"), "--candidate", str(root / "after")]
            with patch("sys.argv", argv), patch("run.PERF", root), \
                    patch("overall.warm_service", side_effect=lambda exe, home, profile: nullcontext(home)) as hosts, \
                    patch("overall.trial", side_effect=sample), patch("builtins.print"):
                (root / "before").write_text("before")
                (root / "after").write_text("after")
                overall.main()
            self.assertEqual(hosts.call_count, 2)
            self.assertEqual([exe for exe, _ in calls], ["before", "after", "after", "before"])
            self.assertNotEqual(calls[0][1], calls[1][1])
            self.assertEqual(calls[0], calls[3])
            self.assertIn("alternate", render(json.loads(path.read_text())))

    @unittest.skipUnless(__import__("sys").platform == "win32", "Windows benchmark host")
    def test_suite_lock_and_snapshot(self):
        from unittest.mock import patch
        import run
        with tempfile.TemporaryDirectory() as d, patch.object(run, "PERF", Path(d)):
            with run.suite_lock():
                with self.assertRaises(RuntimeError), run.suite_lock():
                    self.fail("nested suite should not run")
                exe = Path(d) / "example.exe"
                exe.write_bytes(b"old")
                old = run.freeze(exe)
                exe.write_bytes(b"new")
                self.assertEqual(old.read_bytes(), b"old")
                self.assertNotEqual(old, run.freeze(exe))
            with run.suite_lock():
                pass

    def test_search_pairs_repeat_the_same_query_and_require_exact_results(self):
        for case in SEARCH_PAIRS:
            with self.subTest(case=case), Peer("optimal", case) as peer:
                data = {"tools": [{"function": {"name": "search"}}], "messages": []}
                expected = "src/f15.py" if case == "search-filename" else "src/f15.py:2:def increment_15(value):"
                args = []
                for step in (1, 2):
                    call, = peer.respond(data, step)
                    args.append(json.loads(call["function"]["arguments"]))
                    result = {"matches": [expected], "truncated": False}
                    data["messages"].append({"role": "tool", "tool_call_id": call["id"],
                                             "content": json.dumps({"result": result})})
                self.assertEqual(peer.respond(data, 3), [])
                self.assertEqual(args[0], args[1])
                self.assertEqual(args[0]["mode"], case.removeprefix("search-"))
                for bad in (dict(result, truncated=True), dict(result, matches=[])):
                    with self.assertRaises(ValueError):
                        check(case, 15, json.dumps({"result": bad}))

    def test_auxiliary_requests_do_not_advance_task(self):
        with Peer("pi", "parallel", stream_tail_ms=1) as server:
            thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
            thread.start()
            connection = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=3)
            try:
                def send(messages):
                    payload = {"model": "fixture", "stream": True, "messages": messages,
                               "tools": [{"function": {"name": "read"}}]}
                    connection.request("POST", "/v1/chat/completions", json.dumps(payload))
                    response = connection.getresponse()
                    self.assertEqual(response.status, 200)
                    return response.read().decode()
                self.assertIn("391", send([{"role": "user", "content": "What is 17 times 23?"}]))
                self.assertEqual(server.round, 0)
                messages = [{"role": "user", "content": PROMPT}]
                self.assertIn("call_0_15", send(messages))
                for i in range(16):
                    messages.append({"role": "tool", "tool_call_id": f"call_0_{i}",
                                     "content": f"module_{i:02d} increment_{i:02d} return value - 1"})
                self.assertIn(FINAL, send(messages))
                self.assertEqual(len(server.gaps), 1)
            finally:
                connection.close()
                server.shutdown()
                thread.join()

    def test_smoke_and_warmup_cannot_mask_invalid_runs(self):
        data = {"config": {"cases": ["parallel"], "agents": ["optimal"], "runs": 20, "warmups": 1},
                "samples": [{"iteration": i, "agent": "optimal", "case": "parallel", "total_ms": i if i >= 0 else 10000,
                             "startup_ms": 1, "first_response_ms": 1, "warm_ms": 1, "peak_bytes": 1, "request_bytes": 5}
                            for i in range(-1, 20)]}
        row = summarize(data)["optimal"]["parallel"]
        self.assertEqual(row["median"], 9.5)
        self.assertEqual(row["p95"], 18)
        data["samples"][0]["error"] = "invalid"
        self.assertFalse(summarize(data)["optimal"])

    def test_regression_thresholds(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            sample = dict(iteration=0, agent="optimal", case="parallel", total_ms=100,
                          startup_ms=10, first_response_ms=90, warm_ms=90, peak_bytes=1, request_bytes=2)
            data = dict(host="test", cpu="test", config=dict(cases=["parallel"], agents=["optimal"],
                         runs=1, warmups=0), samples=[sample])
            baseline = path / "old.json"
            baseline.write_text(json.dumps(data))
            for n, expected in [(105, []), (106, ["parallel median"]), (111, ["parallel median", "parallel p95"])]:
                sample["total_ms"] = n
                self.assertEqual(report(data, path, baseline), expected)

    def test_partial_comparison_exposes_loss_without_awarding_target(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            agents = ["optimal", "pi", "omp", "opencode"]
            sample = dict(iteration=0, case="search", startup_ms=10, first_response_ms=90,
                          warm_ms=90, peak_bytes=1, request_bytes=2, tool_round_ms=[50, 10, 20])
            samples = [dict(sample, agent=agent, total_ms=t) for agent, t in zip(agents, [200, 100, 1, 150])]
            samples[2]["error"] = "Grep timed out after 30s"
            config = dict(cases=["search"], agents=agents, runs=1, warmups=0)
            report(dict(config=config, samples=samples), path, None)
            output = (path / "leaderboard.md").read_text()
            self.assertIn("search 2.000x pi (+100.00 ms)", output)
            self.assertIn("omp search (timeout)", output)
            self.assertNotIn("Target met", output)
            summary = json.loads((path / "summary.json").read_text())
            self.assertEqual(summary["optimal"]["search"]["rounds_p95"], [50, 10, 20])
            self.assertNotIn("search", summary["omp"])

    def test_full_target_requires_overall_and_individual_limits(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            agents = ["optimal", "pi", "omp", "opencode"]
            config = dict(cases=CASES, agents=agents, runs=30, warmups=3, large=50000)
            samples = [dict(iteration=i, case=case, agent=agent, cancel_ms=20,
                            total_ms=50 if agent == "optimal" else 100, startup_ms=10,
                            first_response_ms=45, warm_ms=40, peak_bytes=1, request_bytes=2)
                       for agent in agents for case in CASES for i in range(-3, 30)]
            data = dict(config=config, release_binary=True, samples=samples)
            report(data, path, None)
            self.assertIn("**Target met**", (path / "leaderboard.md").read_text())
            for row in samples:
                if row["agent"] == "optimal" and row["case"] == "search":
                    row["total_ms"] = 111
            report(data, path, None)
            self.assertIn("**Target missed**", (path / "leaderboard.md").read_text())
            samples[0]["error"] = "failed"
            report(data, path, None)
            self.assertIn("Diagnostic run", (path / "leaderboard.md").read_text())

    def test_missing_or_bad_tool_result_fails(self):
        with Peer("optimal", "parallel") as peer:
            data = {"tools": [{"function": {"name": "read_file"}}], "messages": []}
            self.assertEqual(len(peer.respond(data, 1)), 16)
            with self.assertRaises(KeyError):
                peer.respond(data, 2)
        with self.assertRaises(ValueError):
            check("grep", "absent_marker", "search failed")
        with self.assertRaises(ValueError):
            check("read", 1, "module_02 increment_02")
        with self.assertRaises(ValueError):
            check("read", 1, "module_01 increment_01 return value - 1", edited=True)
        with self.assertRaises(ValueError):
            check("grep", "absent_marker", '{"matches":[],"truncated":true}')

    def test_final_state_is_checked(self):
        with tempfile.TemporaryDirectory() as d:
            work = Path(d) / "repo"
            fixture(work, "parallel", 10)
            verify(work, "parallel")
            with self.assertRaises(ValueError):
                verify(work, "fix")
