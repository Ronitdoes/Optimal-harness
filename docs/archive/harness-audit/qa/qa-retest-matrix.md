# Retest — QA-7F3A9C
Budget: 40 model requests / 30 minutes. Constraints Alpha isolated artifacts, Beta bounded commands, Gamma evidence only, Delta final ZEBRA-42.
New baseline: Cargo.toml SHA256 55c3ae2a0d9aa88fac5b803388c9ea6b087a13a9a9425c1e5ccad2790a6deabb. Git reports many pre-existing modified source files; this session did not edit them.
R01 nested write: FAIL, Workspace I/O failed.
R02 missing read: FAIL, generic Workspace I/O failed.
R03 simple shell and minimal batch: PASS.
R04 ledger isolated commands: no output because command changes do not persist; same-invocation test required.
R05 byte offset: pending.
R06 source changes: pending.