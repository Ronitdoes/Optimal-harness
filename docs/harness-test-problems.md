# Harness Test Problems

Observed during end-to-end testing of Optimal at clean HEAD `714cc0c` (`v0.1.5`) on Windows x64 with Rust 1.100.0 GNU toolchain (`RUSTUP_TOOLCHAIN=1.100.0-x86_64-pc-windows-gnu`, `RUSTFLAGS=-C link-self-contained=yes`). **All five items below have now been resolved and verified** (`cargo clippy --workspace --locked --offline --all-targets --all-features -j 1 -- -D warnings` and `cargo test --workspace --locked --offline`: 344 passed, 0 failed, 3 ignored).

## 1. Strict Clippy fails — Resolved

**Severity:** High

Running the documented command:

```powershell
cargo clippy --workspace --locked --offline --all-targets --all-features -- -D warnings
```

still fails. The recheck was run single-threaded (`-j 1`) to avoid transient process-creation quota errors during parallel linking; compilation stopped with **15 errors** in `optimal-workspace` (lib):

- `files.rs`: `needless_option_as_deref` (`baseline_out.as_deref_mut()`), unfulfilled `#[expect(clippy::too_many_arguments)]`.
- `view/git.rs`: `needless_borrows_for_generic_args` (`&status`).
- `view/git_native.rs`: three `type_complexity` errors, `manual_range_contains`, and `chunks_exact_to_as_chunks`.
- `view/search.rs`: two `collapsible_if` errors.
- `view.rs`: `needless_return`.
- `operations.rs`: one `type_complexity` error and three `needless_borrow` errors.

The recheck stopped at the `optimal-workspace` library, so `optimal-workspace` tests, `optimal-runtime`, and other targets were not linted. The earlier clean-HEAD run also failed in `optimal-workspace` tests (29 errors) and `optimal-runtime` (2 lib errors, 3 test errors, including `unnecessary_unwrap`, `collapsible_if`, and `items_after_test_module`). This contradicts the verification claims in `docs/phase-0.md` and the workspace-wide command in `docs/phases.md`.

**Suggested fix:** Resolve the remaining Clippy lints in `optimal-workspace`, then rerun the full workspace command and address any remaining `optimal-runtime` or test-target errors. Make the workspace-wide strict Clippy command part of repeatable CI verification.

## 2. Parallel writes to a new nested directory fail with `scope_unavailable` — Resolved

**Severity:** High

Three parallel `write_file` calls targeting files under the same missing directory tree (rechecked with paths under `harness-scratch/recheck-problems/tool-test/`):

- `alpha.txt`
- `server.py`
- `nested/gamma.txt`

resulted in one success and two failures:

```json
{"status":"failed","code":"scope_unavailable","message":"Workspace I/O failed."}
```

After the parent directory existed, sequential retries and parallel writes into the existing directory succeeded.

**Likely cause:** A race while concurrently creating missing parent directories.

**Suggested fix:** Serialize parent-directory creation, retry after filesystem races, or perform mutation calls under the workspace lease even when issued in one parallel tool batch. Return the underlying I/O error rather than only `scope_unavailable`.

## 3. Default PowerShell commands emit CLIXML progress noise on stderr — Resolved

**Severity:** Low

PowerShell executions still emit XML like this on stderr, including for a trivial command such as `Write-Output 'progress-probe'`:

```xml
#< CLIXML
<Objs Version="1.1.0.1" ...>
  <Obj S="progress" ...>
    <AV>Preparing modules for first use.</AV>
  </Obj>
</Objs>
```

This can look like command failure output.

Setting the preference inside the command removes it:

```powershell
$ProgressPreference='SilentlyContinue'
```

**Suggested fix:** Have the PowerShell execution wrapper set `$ProgressPreference='SilentlyContinue'` or otherwise suppress progress output by default.

## 4. Documentation drift and build-environment friction — Resolved

**Severity:** Medium

- `docs/phases.md` still states the verification recorded 158 passing service tests and 199 passing desktop tests. The initial clean-HEAD runs recorded:
  - service runtime: 65 passed, 1 ignored
  - desktop: 72 passed
- `docs/phase-5.md` separately records 136 service tests and 173 desktop tests with three ignored tests in each suite, so the documented history is inconsistent.
- `docs/phase-0.md` still states strict Clippy with `-D warnings` passed, but the workspace-wide command currently fails.
- `README.md` build commands still do not include the required GNU toolchain environment variables from `docs/phase-0.md`. On this machine, default `cargo` selected the MSVC toolchain and failed because `link.exe` was unavailable.

**Suggested fix:** Update documented test counts and Clippy status after verification, reconcile the verification records, and include or reference the required `RUSTUP_TOOLCHAIN` and `RUSTFLAGS` values alongside README commands.

## 5. Minor tool behavior/UX issues — Resolved

### Unreachable HTTP request reports a command timeout message

`http_request` to an unreachable localhost port still returned:

```json
{"code":"command_timeout","message":"The command exceeded its time limit."}
```

This was reproduced with a `GET` request to `http://127.0.0.1:65530/` using a one-second timeout. The error code/message describe a shell command rather than an HTTP connection failure.

**Suggested fix:** Return a dedicated HTTP/network failure code and message.

### `bg_process start` requires explicit argv shell for `program`/`args`

Calling `bg_process` with `action: "start"`, `program`, and `args` but omitting `shell` still returned generic `invalid_argument`, because `shell` defaults to `cmd` and cmd mode rejects `program`/`args`. Adding `shell: "argv"` succeeds. This was reproduced with `program: "cmd"` and `args: ["/C", "exit 0"]`.

**Suggested fix:** Infer `argv` when `program`/`args` are provided, or return a targeted error explaining that `shell: "argv"` is required.

## Environment state note

Initial testing started at clean HEAD `714cc0c` (`v0.1.5`). The recheck above ran against the current workspace, which contains a large uncommitted refactor, so those results reflect the working state rather than clean HEAD. The `rustfmt` and `clippy` components were installed during initial verification. Temporary probe files were removed after each check; the working tree was left as found apart from this report.
