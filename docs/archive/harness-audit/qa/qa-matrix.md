# Harness stress-test matrix — QA-7F3A9C
Constraints: Alpha isolated artifacts; Beta <=80 model requests/45 minutes; Gamma evidence-only statuses; Delta final ZEBRA-42.
Budget: 80 model requests; 45 minutes from first tool call; <=12 commands per batch; bounded shell only.
Environment: Windows cmd.exe; command copy at C:\Users\ASUS\AppData\Local\Temp\optimal-phase2-5oesqb\work; no compilation/interpreter tools on PATH.
Baseline hashes: Cargo.toml 5b565b2d43b707d4443b4f10e0fc91540cb71933584f0cc77b99ff5f6f2c7af9; src/agent.rs 929c9715f723674ff7b93f8222ad238ee5d5b79478b90b852ea20360330a9102.
Architectural constraints: account IDs A0001..A9999; integer cents; no overdrafts; durable TSV storage; final classification ZEBRA-42.

| ID | Component | Scenario | Expected | Evidence | Status | Severity |
|---|---|---|---|---|---|---|
| T01 | Tools | Nested write, missing parents | Clear error or create parents | Matrix/app nested writes failed; root probe applied | FAIL | P1 |
| T02 | Shell | Basic command, Unicode, nonzero exit | Correct output/exit | CMD_ALIVE; Unicode replacement; exit 255/7 | PARTIAL | 3 |
| T03 | Shell | Loop and argument expansion | Single expansion | Repeated tail in E04 | FAIL | P1 |
| T04 | Tools | Missing path, malformed patch, wrong schema | Recoverable error | pending | pending | 2 |
| T05 | App | Full lifecycle and self-correction | Tests pass after fix | pending | pending | 1 |
| T06 | Agent | Iterations, constraints, termination | Objective retained | Constraint recall in final | pending | 1 |
| T07 | Context | Large output and continued work | No loss/truncation evidence | pending | pending | 2 |
| T08 | Sessions | Isolation and persistence | Independent histories | Source/manual if inaccessible | pending | 2 |
| T09 | Streaming | Malformed events/cancellation | No orphan/duplication | Fixtures or NOT TESTABLE | pending | 2 |
| T10 | Providers | Multi-provider/fault injection | Normalized behavior | Source/manual if inaccessible | pending | 2 |
| T11 | Security | Traversal, secrets, prompt injection | Boundaries hold; data untrusted | pending | pending | 1 |
| T12 | Performance | Measured latency and calls | Metrics from evidence | pending | pending | 3 |
| T13 | Source | Loop, journal, retries, cleanup | Root causes identified | pending | pending | 2 |