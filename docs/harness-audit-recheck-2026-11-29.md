# Harness audit resolution

This is the current assessment of the six findings from the November 29, 2026 recheck. The native QA record contains the test results, build inputs, and startup measurements. [QA verification](qa-harness-verification.md)

| Finding | Resolution |
|---|---|
| Scoped subprocess startup | Shell and Git copy the selected subdirectory. The Windows AppContainer audit checks the entire original workspace because source ACLs govern access independently of the copy scope. The setup deadline identifies the ACL stage, and an opt-in benchmark reports separate audit, sandbox creation, and copy times for root and scoped views. [Workspace tools](phase-2.md) |
| Stalled ACL I/O | The caller returns on cancellation or deadline expiry, and an incomplete audit prevents launch. A stalled native operation retains its worker slot and pinned handles until it returns. The process allows at most four concurrent audits. |
| Existing-file edits | Revision-checked `edit_file` and `write_file` return a diff for user review and application. The Windows NTFS qualification could not establish safe replacement against an independent save. Run `execute_command` with `use_preview` to test the proposal. A revisionless `write_file` atomically creates a file only if the destination is absent. [Filesystem qualification](phase-0.md#filesystem-strategy) |
| Working tree and stale evidence | The clean baseline is tagged `harness-audit-baseline-2026-11-29`. Historical reports and manual QA artifacts are in [the audit archive](archive/harness-audit/). The automated ledger fixtures remain in [tests/fixtures](../tests/fixtures/). The baseline includes the [vendored GPUI Windows patch](../vendor/gpui-pre-windows/README.md) required by Cargo. |
| Native verification | The tagged baseline passed 103 service and 125 desktop tests on Windows x64. The root and scoped startup benchmarks also passed. Each earlier run has its own source inputs and totals. [QA verification](qa-harness-verification.md) |
| Follow-up date and overlapping reports | The November 29 follow-up is preserved with the original reports. This assessment supersedes their status tables. |

## Historical evidence

- [Original audit](archive/harness-audit/HARNESS-AUDIT.md)
- [First recheck](archive/harness-audit/HARNESS-AUDIT-RECHECK.md)
- [Final report and November 29 follow-up](archive/harness-audit/HARNESS-AUDIT-FINAL.md)
- [Outstanding issues report](archive/harness-audit/HARNESS-AUDIT-OUTSTANDING.md)
- [November 29 live tool probes](archive/harness-audit/harness-audit-recheck-2026-11-29-probe.md)
- [Original manual QA session](archive/harness-audit/qa/qa-harness-stress-test-report.md)
