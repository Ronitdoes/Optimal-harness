use super::{Error, Result, SubprocessDeadline, paths::wide};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    Globalization::{CP_OEMCP, MultiByteToWideChar},
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::ReadFile,
    System::{
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Pipes::{CreatePipe, PeekNamedPipe},
        Threading::{
            CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
            STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

pub(super) const OUTPUT_LIMIT: usize = 48 * 1024;

#[cfg(test)]
#[test]
fn closing_the_runner_job_terminates_processes_without_normal_cleanup() {
    use windows_sys::Win32::System::{
        JobObjects::JobObjectBasicProcessIdList,
        Threading::{GetProcessId, OpenProcess, PROCESS_SYNCHRONIZE},
    };

    #[repr(C)]
    #[derive(Default)]
    struct ProcessList {
        assigned: u32,
        listed: u32,
        ids: [usize; 32],
    }

    let temp = crate::test_scratch();
    let work = temp.path();
    std::fs::write(
        work.join("hold.cmd"),
        "@echo off\r\nstart \"\" /b cmd.exe /d /c child.cmd\r\n:hold\r\ngoto hold\r\n",
    )
    .unwrap();
    std::fs::write(
        work.join("child.cmd"),
        "@echo off\r\necho ready>child.ready\r\n:hold\r\ngoto hold\r\n",
    )
    .unwrap();
    let program = system32().unwrap().join("cmd.exe");
    let environment = host_environment(env::vars_os(), None);
    let mut line = command_line(&program, Arguments::Cmd("hold.cmd", false)).unwrap();
    let (stdin, stdin_write) = pipe(true).unwrap();
    let (_stdout, stdout) = pipe(false).unwrap();
    let (_stderr, stderr) = pipe(false).unwrap();
    drop(stdin_write);
    let job = Job::new().unwrap();
    let shell = Process {
        work,
        environment: &environment,
    }
    .launch(&job, &program, &mut line, [&stdin, &stdout, &stderr])
    .unwrap();
    drop((stdin, stdout, stderr));
    let ready = work.join("child.ready");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.is_file() {
        assert!(Instant::now() < deadline, "runner descendant did not start");
        thread::sleep(Duration::from_millis(10));
    }
    let mut list = ProcessList::default();
    check(unsafe {
        QueryInformationJobObject(
            job.handle.as_raw_handle(),
            JobObjectBasicProcessIdList,
            (&raw mut list).cast(),
            size_of::<ProcessList>() as u32,
            null_mut(),
        )
    })
    .unwrap();
    let shell_id = unsafe { GetProcessId(shell.as_raw_handle()) } as usize;
    let children: Vec<_> = list.ids[..list.listed as usize]
        .iter()
        .filter(|&&id| id != shell_id)
        .map(|&id| owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, id as u32) }).unwrap())
        .collect();
    assert!(!children.is_empty());
    drop(job);
    for process in std::iter::once(shell).chain(children) {
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 5_000) },
            WAIT_OBJECT_0
        );
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ShellKind {
    Cmd,
    PowerShell,
    Pwsh,
    Argv,
}

pub(super) enum ShellInvocation<'a> {
    Cmd {
        command: &'a str,
        unicode: bool,
    },
    PowerShell {
        pwsh: bool,
        script: &'a str,
    },
    Argv {
        program: &'a str,
        args: &'a [String],
    },
}

pub(super) type ResolvedInvocation = (PathBuf, Vec<OsString>, Option<(String, tempfile::TempPath)>);

impl<'a> ShellInvocation<'a> {
    pub(super) fn summary(&self) -> String {
        match self {
            Self::Cmd { command, .. }
            | Self::PowerShell {
                script: command, ..
            } => (*command).to_owned(),
            Self::Argv { program, args } => {
                if args.is_empty() {
                    (*program).to_owned()
                } else {
                    format!("{program} {}", args.join(" "))
                }
            }
        }
    }

    pub(super) fn resolve(
        &self,
        work: &Path,
        path_env: Option<&OsStr>,
        script_dir: Option<&Path>,
        interactive: bool,
    ) -> Result<ResolvedInvocation> {
        match self {
            Self::Cmd { command, .. } => {
                let cmd = system32()?.join("cmd.exe");
                let staged = prepare_cmd_script(command, script_dir)?;
                let mut extra = Vec::new();
                if let Some((path, _)) = &staged {
                    extra.push(OsString::from(path));
                }
                let _ = extra;
                Ok((cmd, Vec::new(), staged))
            }
            Self::PowerShell { script, pwsh } => {
                let exe = if *pwsh {
                    let exe = path_env
                        .into_iter()
                        .flat_map(env::split_paths)
                        .filter(|dir| dir.is_absolute() && dir != work)
                        .map(|dir| dir.join("pwsh.exe"))
                        .find(|exe| exe.is_file())
                        .ok_or(Error::ProgramUnavailable)?;
                    resolve_app_alias(exe)
                } else {
                    powershell_executable(path_env, script)?
                };
                let args = powershell_args(script, interactive);
                if is_windowsapps_path(&exe) {
                    let mut batch = String::from("@echo off\r\n\"");
                    batch.push_str(&exe.to_string_lossy());
                    batch.push('"');
                    for arg in &args {
                        batch.push(' ');
                        batch.push_str(&arg.to_string_lossy());
                    }
                    batch.push_str("\r\n");
                    let staged = stage_cmd_script(&batch, script_dir)?;
                    Ok((system32()?.join("cmd.exe"), Vec::new(), Some(staged)))
                } else {
                    Ok((exe, args, None))
                }
            }
            Self::Argv { program, args } => Ok((
                resolve_program(program, work, path_env)?,
                args.iter().map(OsString::from).collect(),
                None,
            )),
        }
    }
}

fn powershell_executable(path_env: Option<&OsStr>, script: &str) -> Result<PathBuf> {
    let sys = system32()?.join("WindowsPowerShell/v1.0/powershell.exe");
    if sys.is_file() || crate::diagnostics::powershell(script) {
        return Ok(sys);
    }
    resolve_program("powershell.exe", Path::new("."), path_env)
}

fn powershell_args(script: &str, interactive: bool) -> Vec<OsString> {
    use base64::Engine;
    let wrapped = format!(
        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\r\n\
         $OutputEncoding = [Console]::OutputEncoding\r\n\
         $PSDefaultParameterValues['Out-File:Encoding'] = 'utf8'\r\n\
         $ProgressPreference = 'SilentlyContinue'\r\n\
         {script}\r\n\
         if ($null -ne $LASTEXITCODE) {{ exit $LASTEXITCODE }}"
    );
    let mut bytes = Vec::with_capacity(wrapped.len() * 2);
    for unit in wrapped.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let mut args: Vec<OsString> = vec!["-NoLogo".into(), "-NoProfile".into()];
    if !interactive {
        args.push("-NonInteractive".into());
    }
    args.extend([
        "-ExecutionPolicy".into(),
        "Bypass".into(),
        "-EncodedCommand".into(),
        encoded.into(),
    ]);
    args
}

pub(super) fn resolve_program(
    program: &str,
    work: &Path,
    path_env: Option<&OsStr>,
) -> Result<PathBuf> {
    if program.is_empty() || program.contains('\0') {
        return Err(Error::Invalid);
    }
    let candidate = Path::new(program);
    if candidate.is_absolute() {
        return candidate
            .is_file()
            .then(|| candidate.to_path_buf())
            .ok_or(Error::ProgramUnavailable);
    }
    if program.contains(['/', '\\']) {
        let joined = work.join(candidate);
        return joined
            .is_file()
            .then_some(joined)
            .ok_or(Error::ProgramUnavailable);
    }
    let exts: Vec<String> = env::var_os("PATHEXT")
        .map(|raw| {
            raw.to_string_lossy()
                .split(';')
                .filter(|ext| !ext.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| vec![".COM".into(), ".EXE".into(), ".BAT".into(), ".CMD".into()]);
    let has_ext = candidate.extension().is_some();
    let search_dirs =
        std::iter::once(work.to_path_buf()).chain(path_env.into_iter().flat_map(env::split_paths));
    for dir in search_dirs {
        let direct = dir.join(program);
        if has_ext {
            if direct.is_file() {
                return Ok(resolve_app_alias(direct));
            }
        } else {
            for ext in &exts {
                let with_ext = dir.join(format!("{program}{ext}"));
                if with_ext.is_file() {
                    return Ok(resolve_app_alias(with_ext));
                }
            }
            if direct.is_file() {
                return Ok(resolve_app_alias(direct));
            }
        }
    }
    Err(Error::ProgramUnavailable)
}

fn is_windowsapps_path(path: &Path) -> bool {
    path.to_string_lossy()
        .to_ascii_lowercase()
        .contains("\\windowsapps\\")
}

fn resolve_app_alias(path: PathBuf) -> PathBuf {
    if !is_windowsapps_path(&path) {
        return path;
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return path;
    };
    if !name.eq_ignore_ascii_case("pwsh.exe") {
        return path;
    }
    let Some(module_path) = env::var_os("PSModulePath") else {
        return path;
    };
    for module_dir in env::split_paths(&module_path) {
        if !module_dir.is_absolute() {
            continue;
        }
        for ancestor in module_dir.ancestors() {
            let Some(folder) = ancestor.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if folder
                .to_ascii_lowercase()
                .starts_with("microsoft.powershell_")
            {
                let exe = ancestor.join("pwsh.exe");
                if exe.is_file() {
                    return exe;
                }
                break;
            }
        }
    }
    path
}

pub(super) fn self_termination_note(command: &str, code: Option<u32>) -> Option<&'static str> {
    if code != Some(u32::MAX) {
        return None;
    }
    let lower = command.to_ascii_lowercase();
    let looks_like_kill = [
        "stop-process",
        "taskkill",
        "win32_process",
        "terminate(",
        "call terminate",
        "remove-ciminstance",
        "wmic",
        "kill ",
        "kill(",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    looks_like_kill.then_some(
        "The command exited with -1 (4294967295) while running a process-kill filter; the pattern likely matched its own shell command line. Use bg_process with action 'stop' to stop managed background processes safely.",
    )
}

pub(super) fn host_argv_with_env(
    work: &Path,
    program: &Path,
    args: &[OsString],
    extra: &[(&str, &str)],
    deadline: SubprocessDeadline<'_>,
    limit: usize,
) -> Result<Captured> {
    let mut vars = curated_host_vars(env::vars_os(), None);
    for &(key, value) in extra {
        set_var_case_insensitive(&mut vars, key, OsString::from(value));
    }
    let environment = sorted_environment_block(vars);
    Process {
        work,
        environment: &environment,
    }
    .run_until(program, Arguments::Argv(args), deadline, limit, None)
}

pub(super) fn host_argv_search(
    work: &Path,
    program: &Path,
    args: &[OsString],
    extra: &[(&str, &str)],
    deadline: SubprocessDeadline<'_>,
    limit: usize,
    max_candidates: usize,
) -> Result<Option<Vec<u8>>> {
    let mut vars = curated_host_vars(env::vars_os(), None);
    for &(key, value) in extra {
        set_var_case_insensitive(&mut vars, key, OsString::from(value));
    }
    let environment = sorted_environment_block(vars);
    let mut cmd_line = command_line(program, Arguments::Argv(args))?;
    let job = Job::new()?;
    let (stdout, stdout_write) = pipe(false)?;
    let (stderr, stderr_write) = pipe(false)?;
    let (stdin_read, stdin) = pipe(true)?;
    drop(stdin);
    deadline.check(Error::SetupTimeout("starting search"))?;
    let process = Process {
        work,
        environment: &environment,
    }
    .launch(
        &job,
        program,
        &mut cmd_line,
        [&stdin_read, &stdout_write, &stderr_write],
    )?;
    drop((stdin_read, stdout_write, stderr_write));
    let mut out = Vec::new();
    let mut err_buf = Vec::new();
    let mut nul_count = 0usize;
    let mut exit_code: Option<u32> = None;
    let outcome: Result<Option<Vec<u8>>> = loop {
        if let Err(err) = deadline.check(Error::Timeout) {
            break match err {
                Error::Cancelled => Err(Error::Cancelled),
                _ => Ok(None),
            };
        }
        let mut read_any = false;
        let err_read = drain(&stderr, &mut err_buf, 1)?;
        if err_read > 0 {
            break Ok(None);
        }
        let remaining = limit.saturating_sub(out.len());
        if remaining == 0 {
            let mut overflow = Vec::new();
            if drain(&stdout, &mut overflow, 1)? > 0 {
                break Ok(None);
            }
        } else {
            let prev = out.len();
            let got = drain(&stdout, &mut out, remaining)?;
            if got > 0 {
                read_any = true;
                nul_count += memchr::memchr_iter(0, &out[prev..]).count();
                if nul_count > max_candidates {
                    break Ok(None);
                }
            }
        }
        let wait = if read_any {
            0
        } else if out.is_empty() {
            1
        } else {
            2
        };
        match unsafe { WaitForSingleObject(process.as_raw_handle(), wait) } {
            WAIT_OBJECT_0 if !read_any && exit_code.is_some() => {
                break if matches!(exit_code, Some(0 | 1)) && err_buf.is_empty() {
                    Ok(Some(out))
                } else {
                    Ok(None)
                };
            }
            WAIT_OBJECT_0 => {
                let mut code = 0;
                check(unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) })?;
                exit_code = Some(code);
            }
            WAIT_TIMEOUT => (),
            _ => {
                break Err(io::Error::last_os_error().into());
            }
        }
    };
    job.finish()?;
    outcome
}

pub(super) fn host_invocation(
    credential_filter: Option<fn(&OsStr) -> bool>,
    work: &Path,
    invocation: ShellInvocation<'_>,
    deadline: SubprocessDeadline<'_>,
    limit: usize,
    on_output: Option<optimal_core::tools::ToolOutputSink<'_>>,
) -> Result<Captured> {
    let vars = curated_host_vars(env::vars_os(), credential_filter);
    let path_val = vars
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.clone());
    let environment = sorted_environment_block(vars);
    let (program, argv, staged) = invocation.resolve(work, path_val.as_deref(), None, false)?;
    let arguments = match (&invocation, &staged) {
        (ShellInvocation::Cmd { unicode, .. }, Some((cmd_path, _))) => {
            Arguments::Cmd(cmd_path, *unicode)
        }
        (ShellInvocation::Cmd { command, unicode }, None) => Arguments::Cmd(command, *unicode),
        (ShellInvocation::PowerShell { .. }, Some((cmd_path, _))) => {
            Arguments::Cmd(cmd_path, false)
        }
        (ShellInvocation::PowerShell { .. } | ShellInvocation::Argv { .. }, _) => {
            Arguments::Argv(&argv)
        }
    };
    Process {
        work,
        environment: &environment,
    }
    .run_until(&program, arguments, deadline, limit, on_output)
}

fn prepare_cmd_script(
    command: &str,
    script_dir: Option<&Path>,
) -> Result<Option<(String, tempfile::TempPath)>> {
    if !command.contains(['\r', '\n']) {
        return Ok(None);
    }
    let mut script = String::from("@echo off\r\n");
    for line in command
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
    {
        script.push_str(line);
        script.push_str("\r\n");
    }
    Ok(Some(stage_cmd_script(&script, script_dir)?))
}

fn stage_cmd_script(
    script: &str,
    script_dir: Option<&Path>,
) -> Result<(String, tempfile::TempPath)> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("optimal-cmd-").suffix(".cmd");
    let mut file = match script_dir {
        Some(dir) => builder.tempfile_in(dir)?,
        None => builder.tempfile()?,
    };
    file.write_all(script.as_bytes())?;
    file.flush()?;
    let path = file.into_temp_path();
    let quoted = format!("\"{}\"", path.display());
    Ok((quoted, path))
}

const ALLOWED_HOST_VARS: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "CARGO_HOME",
    "CHERE_INVOKING",
    "COLORTERM",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "COMSPEC",
    "CONDA_PREFIX",
    "DOTNET_ROOT",
    "GOCACHE",
    "GOMODCACHE",
    "GOPATH",
    "GOROOT",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "JAVA_HOME",
    "LANG",
    "LC_ALL",
    "LOCALAPPDATA",
    "MSYS2_PATH_TYPE",
    "NO_COLOR",
    "NO_PROXY",
    "NPM_CONFIG_CACHE",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATH",
    "PATHEXT",
    "PIP_CACHE_DIR",
    "PNPM_HOME",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_IDENTIFIER",
    "PROCESSOR_LEVEL",
    "PROCESSOR_REVISION",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "PUBLIC",
    "RUSTUP_HOME",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TERM",
    "TMP",
    "USERPROFILE",
    "UV_CACHE_DIR",
    "VIRTUAL_ENV",
    "WINDIR",
];

fn is_allowed_host_var(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else {
        return false;
    };
    let bytes = text.as_bytes();
    if bytes.len() > 32 {
        return false;
    }
    let mut upper = [0u8; 32];
    for (dst, &src) in upper.iter_mut().zip(bytes) {
        *dst = src.to_ascii_uppercase();
    }
    let Ok(key) = std::str::from_utf8(&upper[..bytes.len()]) else {
        return false;
    };
    ALLOWED_HOST_VARS.binary_search(&key).is_ok()
}

fn set_var_case_insensitive(vars: &mut Vec<(OsString, OsString)>, key: &str, value: OsString) {
    if let Some((_, existing)) = vars
        .iter_mut()
        .find(|(name, _)| name.to_string_lossy().eq_ignore_ascii_case(key))
    {
        *existing = value;
    } else {
        vars.push((OsString::from(key), value));
    }
}

pub(super) fn curated_host_vars(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    credential_filter: Option<fn(&OsStr) -> bool>,
) -> Vec<(OsString, OsString)> {
    let mut vars: Vec<_> = vars
        .into_iter()
        .filter(|(name, _)| {
            is_allowed_host_var(name)
                && !is_host_secret(name)
                && !credential_filter.is_some_and(|filter| filter(name))
        })
        .collect();
    set_var_case_insensitive(&mut vars, "PYTHONUTF8", OsString::from("1"));
    set_var_case_insensitive(&mut vars, "PYTHONIOENCODING", OsString::from("utf-8"));
    vars
}

pub(super) fn sorted_environment_block(mut vars: Vec<(OsString, OsString)>) -> Vec<u16> {
    vars.sort_by_cached_key(|(name, _)| name.to_string_lossy().to_uppercase());
    environment_block(
        vars.iter()
            .map(|(name, value)| (name.as_os_str(), value.as_os_str())),
    )
}

#[cfg(test)]
pub(super) fn host_environment(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    credential_filter: Option<fn(&OsStr) -> bool>,
) -> Vec<u16> {
    sorted_environment_block(curated_host_vars(vars, credential_filter))
}

fn is_host_secret(name: &OsStr) -> bool {
    let upper = name.to_string_lossy().to_ascii_uppercase();
    matches!(upper.as_str(), "SSH_AUTH_SOCK" | "SSH_AGENT_PID")
        || ["AWS_", "GH_", "GITHUB_"]
            .into_iter()
            .any(|prefix| upper.starts_with(prefix))
        || [
            "_TOKEN",
            "_KEY",
            "_SECRET",
            "_PAT",
            "_PASSWORD",
            "_PASSPHRASE",
        ]
        .into_iter()
        .any(|suffix| upper.ends_with(suffix))
}

fn environment_block<'a>(vars: impl IntoIterator<Item = (&'a OsStr, &'a OsStr)>) -> Vec<u16> {
    let mut block = Vec::new();
    for (key, value) in vars {
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(wide(value));
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

#[test]
fn host_environment_uses_curated_allowlist_and_strips_secrets() {
    let block = host_environment(
        [
            ("SystemRoot", r"C:\Windows"),
            ("Path", r"C:\Tools"),
            ("CARGO_HOME", r"C:\Cargo"),
            ("UNRELATED_SESSION_VAR", "should_not_pass"),
            ("MY_CUSTOM_FLAG", "should_not_pass"),
            ("OpenRouter_API_Key", "placeholder"),
            ("ProviderAuth", "placeholder"),
            ("Gh_Token", "placeholder"),
            ("GitHub_Enterprise", "placeholder"),
            ("aws_profile", "placeholder"),
            ("ssh_auth_sock", "placeholder"),
            ("SSH_AGENT_PID", "placeholder"),
            ("test_token", "placeholder"),
            ("test_key", "placeholder"),
            ("test_secret", "placeholder"),
            ("test_pat", "placeholder"),
            ("test_password", "placeholder"),
            ("test_passphrase", "placeholder"),
        ]
        .map(|(name, value)| (name.into(), value.into())),
        Some(|name| name.eq_ignore_ascii_case("ProviderAuth")),
    );
    assert_eq!(
        String::from_utf16(&block).unwrap(),
        "CARGO_HOME=C:\\Cargo\0Path=C:\\Tools\0PYTHONIOENCODING=utf-8\0PYTHONUTF8=1\0SystemRoot=C:\\Windows\0\0"
    );
}

pub(crate) struct BrowserProcess(Option<Job>);

pub(super) fn launch_mcp(
    work: &Path,
    command: &[String],
    environment: &std::collections::BTreeMap<String, String>,
    credential_filter: Option<fn(&OsStr) -> bool>,
) -> Result<(Job, std::fs::File, std::fs::File)> {
    let (program, arguments) = command.split_first().ok_or(super::Error::Invalid)?;
    let path = Path::new(program);
    let exe = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let mut file = path.to_path_buf();
        if file.extension().is_none() {
            file.set_extension("exe");
        }
        let path = env::var_os("PATH").unwrap_or_default();
        env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(&file))
            .find(|exe| exe.is_file() && exe.canonicalize().is_ok_and(|p| !p.starts_with(work)))
            .ok_or(Error::ProgramUnavailable)?
    };
    let args = arguments.iter().map(OsString::from).collect::<Vec<_>>();
    let mut line = command_line(&exe, Arguments::Argv(&args))?;
    let mut vars = curated_host_vars(env::vars_os(), credential_filter);
    for (name, value) in environment {
        set_var_case_insensitive(&mut vars, name, value.into());
    }
    let (stdin, send) = pipe(true)?;
    let (receive, stdout) = pipe(false)?;
    let stderr: OwnedHandle = std::fs::OpenOptions::new().write(true).open("NUL")?.into();
    check(unsafe {
        SetHandleInformation(
            stderr.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    })?;
    let job = Job::new()?;
    Process {
        work,
        environment: &sorted_environment_block(vars),
    }
    .launch(&job, &exe, &mut line, [&stdin, &stdout, &stderr])?;
    Ok((job, receive.into(), send.into()))
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            let _ = job.finish();
        }
    }
}

impl BrowserProcess {
    pub(crate) fn launch(
        program: &Path,
        profile: &Path,
        mut args: Vec<OsString>,
    ) -> io::Result<(Self, std::fs::File, std::fs::File)> {
        let (read, send) = pipe(true)?;
        let (receive, write) = pipe(false)?;
        args.push(
            format!(
                "--remote-debugging-io-pipes={},{}",
                read.as_raw_handle() as usize,
                write.as_raw_handle() as usize
            )
            .into(),
        );
        args.push("about:blank".into());
        let mut line = command_line(program, Arguments::Argv(&args)).map_err(io::Error::other)?;
        let job = Job::new().map_err(io::Error::other)?;
        let environment = sorted_environment_block(curated_host_vars(env::vars_os(), None));
        let process = Process {
            work: profile,
            environment: &environment,
        };
        let (stdin, _) = pipe(true)?;
        let (_, stdout) = pipe(false)?;
        let (_, stderr) = pipe(false)?;
        process
            .launch(
                &job,
                program,
                &mut line,
                [&stdin, &stdout, &stderr, &read, &write],
            )
            .map_err(io::Error::other)?;
        Ok((Self(Some(job)), receive.into(), send.into()))
    }
}

struct Process<'a> {
    work: &'a Path,
    environment: &'a [u16],
}

impl Process<'_> {
    fn run_until(
        &self,
        program: &Path,
        arguments: Arguments<'_>,
        deadline: SubprocessDeadline<'_>,
        limit: usize,
        on_output: Option<optimal_core::tools::ToolOutputSink<'_>>,
    ) -> Result<Captured> {
        let started = Instant::now();
        let check = || deadline.check(Error::SetupTimeout("starting the command"));
        check()?;
        let mut command_line = command_line(program, arguments)?;
        let job = Job::new()?;
        let (stdout, stdout_write) = pipe(false)?;
        let (stderr, stderr_write) = pipe(false)?;
        let (stdin_read, stdin) = pipe(true)?;
        drop(stdin);
        check()?;
        let process = self.launch(
            &job,
            program,
            &mut command_line,
            [&stdin_read, &stdout_write, &stderr_write],
        )?;
        drop((stdin_read, stdout_write, stderr_write));
        let result = capture(&process, &stdout, &stderr, deadline, limit, on_output);
        #[cfg(test)]
        let job = if QUERY_ONLY_CLEANUP.get() {
            job.query_only()
        } else {
            job
        };
        job.finish()?;
        let mut captured = result?;
        captured.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        captured.timeout_seconds = deadline.timeout.as_secs();
        if captured.stop.is_some() {
            drain_all(
                &stdout,
                &stderr,
                &mut captured.stdout,
                &mut captured.stderr,
                limit,
            )?;
        }
        Ok(captured)
    }

    fn launch<const N: usize>(
        &self,
        job: &Job,
        program: &Path,
        arguments: &mut [u16],
        handles: [&OwnedHandle; N],
    ) -> Result<OwnedHandle> {
        let jobs = [job.handle.as_raw_handle()];
        let inherited = handles.map(AsRawHandle::as_raw_handle);
        let mut attributes = Attributes::new(2)?;
        unsafe {
            attributes.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
            attributes.add(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
        }
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = inherited[0];
        startup.StartupInfo.hStdOutput = inherited[1];
        startup.StartupInfo.hStdError = inherited[2];
        startup.lpAttributeList = attributes.raw();
        let mut process = PROCESS_INFORMATION::default();
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
        check(unsafe {
            CreateProcessW(
                wide(program).as_ptr(),
                arguments.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                self.environment.as_ptr().cast(),
                wide(self.work).as_ptr(),
                &startup.StartupInfo,
                &mut process,
            )
        })
        .map_err(|error| {
            Error::Runner(io::Error::new(
                error.kind(),
                format!("CreateProcessW: {error}"),
            ))
        })?;
        let thread = owned(process.hThread)?;
        drop(thread);
        Ok(owned(process.hProcess)?)
    }
}

pub(super) fn system32() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("SystemRoot").ok_or_else(|| Error::scope(None, "SystemRoot is unset"))?,
    )
    .join("System32"))
}

pub(super) enum Arguments<'a> {
    Argv(&'a [OsString]),
    Cmd(&'a str, bool),
}

pub(super) fn command_line(program: &Path, arguments: Arguments<'_>) -> Result<Vec<u16>> {
    let mut line = vec![b'"' as u16];
    line.extend(program.as_os_str().encode_wide());
    line.push(b'"' as u16);
    match arguments {
        Arguments::Argv(args) => {
            for arg in args {
                line.push(b' ' as u16);
                quote(arg, &mut line);
            }
        }
        Arguments::Cmd(command, unicode) => {
            let flags = if unicode {
                " /D /S /U /C \""
            } else {
                " /D /S /C \""
            };
            line.extend(flags.encode_utf16());
            line.extend(command.encode_utf16());
            line.push(b'"' as u16);
        }
    }
    if line.contains(&0) {
        return Err(Error::Invalid);
    }
    const MAX_COMMAND_LINE: usize = 29_999;
    if line.len() > MAX_COMMAND_LINE {
        return Err(Error::CommandLineLimit {
            limit: MAX_COMMAND_LINE,
        });
    }
    line.push(0);
    Ok(line)
}

pub(super) fn decode_shell_output(bytes: &[u8], unicode: bool, truncated: bool) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if !bytes.contains(&0) {
        return decode_utf8_or_oem(bytes, truncated);
    }
    if !unicode && looks_like_utf16le(bytes) && !has_non_utf16_trailing_line(bytes) {
        return decode_utf16le(bytes, truncated);
    }
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if let Some(utf16_len) = utf16le_segment_len(rest, unicode) {
            let is_last = i + utf16_len == bytes.len();
            out.push_str(&decode_utf16le(&rest[..utf16_len], truncated && is_last));
            i += utf16_len;
        } else {
            let line_len = utf8_segment_len(rest);
            let is_last = i + line_len == bytes.len();
            out.push_str(&decode_utf8_or_oem(&rest[..line_len], truncated && is_last));
            i += line_len;
        }
    }
    out
}

fn decode_utf16le(bytes: &[u8], truncated: bool) -> String {
    let (pairs, remainder) = bytes.as_chunks::<2>();
    let mut units: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
    if truncated
        && units
            .last()
            .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
    {
        units.pop();
    }
    let mut text = String::from_utf16_lossy(units.strip_prefix(&[0xfeff]).unwrap_or(&units));
    if !truncated && !remainder.is_empty() {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text
}

fn decode_utf8_or_oem(bytes: &[u8], truncated: bool) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => return text.to_owned(),
        Err(error) if truncated && error.error_len().is_none() => {
            return String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned();
        }
        Err(_) => (),
    }
    let mut units = vec![0; bytes.len()];
    let count = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            units.as_mut_ptr(),
            units.len() as i32,
        )
    };
    if count == 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&units[..count as usize])
}

fn utf16le_line_end(bytes: &[u8]) -> usize {
    let mut pos = 0;
    while pos + 1 < bytes.len() {
        if bytes[pos] == b'\n' && bytes[pos + 1] == 0 {
            return pos + 2;
        }
        pos += 2;
    }
    bytes.len()
}

fn utf16le_segment_len(rest: &[u8], unicode: bool) -> Option<usize> {
    if rest.starts_with(&[0xff, 0xfe]) && rest.len() >= 4 {
        return Some(utf16le_line_end(rest));
    }
    if !rest.contains(&0) {
        return None;
    }
    let end = utf16le_line_end(rest);
    let seg = &rest[..end];
    if looks_like_utf16le(seg) {
        return Some(end);
    }
    let has_utf16_eol = seg.ends_with(&[b'\r', 0, b'\n', 0])
        || (unicode && seg.len() >= 2 && seg.ends_with(&[b'\n', 0]));
    if has_utf16_eol && seg.len().is_multiple_of(2) && odd_nulls_dominate(seg) {
        return Some(end);
    }
    if unicode && seg.len() == 2 && seg[0] != 0 && seg[1] == 0 {
        return Some(2);
    }
    None
}

fn utf8_segment_len(rest: &[u8]) -> usize {
    if let Some(pos) = rest.iter().position(|&b| b == b'\n') {
        let candidate = &rest[..=pos];
        if !candidate.contains(&0) {
            return pos + 1;
        }
    }
    for idx in 1..rest.len() {
        if rest[idx..].starts_with(&[0xff, 0xfe]) {
            return idx;
        }
        if rest[idx] == 0 && idx > 0 && rest[idx - 1] != 0 {
            let start = idx - 1;
            if start > 0 && utf16le_segment_len(&rest[start..], true).is_some() {
                return start;
            }
        }
    }
    rest.len()
}

fn odd_nulls_dominate(bytes: &[u8]) -> bool {
    let odd_nulls = bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    let even_nulls = bytes.iter().step_by(2).filter(|&&b| b == 0).count();
    odd_nulls > even_nulls
}

fn has_non_utf16_trailing_line(bytes: &[u8]) -> bool {
    let mut pos = 0;
    while pos < bytes.len() {
        let len = utf16le_line_end(&bytes[pos..]);
        if !looks_like_utf16le(&bytes[pos..pos + len]) && !bytes[pos..].starts_with(&[0xff, 0xfe]) {
            return true;
        }
        pos += len;
    }
    false
}

fn looks_like_utf16le(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xff, 0xfe]) && bytes.len() >= 4 {
        return true;
    }
    if bytes.len() < 4 || !bytes.contains(&0) {
        return false;
    }
    let pairs = bytes.len() / 2;
    let odd_nulls = bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    let even_nulls = bytes.iter().step_by(2).filter(|&&b| b == 0).count();
    odd_nulls * 2 >= pairs && even_nulls * 8 <= pairs
}

fn quote(arg: &OsStr, line: &mut Vec<u16>) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    const SPACE: u16 = b' ' as u16;
    const TAB: u16 = b'\t' as u16;
    let needs_quotes = arg.is_empty()
        || arg
            .encode_wide()
            .any(|unit| unit == SPACE || unit == TAB || unit == QUOTE);
    if !needs_quotes {
        line.extend(arg.encode_wide());
        return;
    }
    line.push(QUOTE);
    let mut slashes = 0;
    for character in arg.encode_wide() {
        if character == SLASH {
            slashes += 1;
            continue;
        }
        if character == QUOTE {
            slashes = slashes * 2 + 1;
        }
        line.extend(std::iter::repeat_n(SLASH, slashes));
        slashes = 0;
        line.push(character);
    }
    line.extend(std::iter::repeat_n(SLASH, slashes * 2));
    line.push(QUOTE);
}

pub(super) struct Captured {
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) code: Option<u32>,
    pub(super) truncated: bool,
    pub(super) stop: Option<CommandStop>,
    pub(super) elapsed_ms: u64,
    pub(super) timeout_seconds: u64,
}

#[derive(Clone, Copy)]
pub(super) enum CommandStop {
    Cancelled,
    Timeout,
}

fn decode_live_tail(bytes: &[u8]) -> String {
    const LIVE_TAIL_BYTES: usize = 16 * 1024;
    let slice = if bytes.len() > LIVE_TAIL_BYTES {
        &bytes[bytes.len() - LIVE_TAIL_BYTES..]
    } else {
        bytes
    };
    String::from_utf8_lossy(slice).into_owned()
}

fn capture(
    process: &OwnedHandle,
    stdout: &OwnedHandle,
    stderr: &OwnedHandle,
    deadline: SubprocessDeadline<'_>,
    limit: usize,
    on_output: Option<optimal_core::tools::ToolOutputSink<'_>>,
) -> Result<Captured> {
    let mut captured = Captured {
        stdout: Vec::new(),
        stderr: Vec::new(),
        code: None,
        truncated: false,
        stop: None,
        elapsed_ms: 0,
        timeout_seconds: 0,
    };
    let mut last_emit = Instant::now() - Duration::from_millis(200);
    let mut dirty = false;
    let mut overflow = Vec::new();
    loop {
        if let Err(error) = deadline.check(Error::Timeout) {
            captured.stop = Some(match error {
                Error::Cancelled => CommandStop::Cancelled,
                _ => CommandStop::Timeout,
            });
            captured.code = None;
            return Ok(captured);
        }
        let remaining = limit - captured.stdout.len() - captured.stderr.len();
        let progress = if remaining == 0 {
            overflow.clear();
            let discarded = drain(stdout, &mut overflow, usize::MAX)?
                + drain(stderr, &mut overflow, usize::MAX)?;
            captured.truncated |= discarded > 0;
            discarded > 0
        } else {
            let read_stdout = drain(stdout, &mut captured.stdout, remaining)?;
            let read_stderr = drain(stderr, &mut captured.stderr, remaining - read_stdout)?;
            read_stdout + read_stderr > 0
        };
        if progress && remaining > 0 {
            dirty = true;
        }
        if dirty
            && let Some(sink) = on_output
            && last_emit.elapsed() >= Duration::from_millis(120)
        {
            sink(
                &decode_live_tail(&captured.stdout),
                &decode_live_tail(&captured.stderr),
            );
            last_emit = Instant::now();
            dirty = false;
        }
        let wait = if progress { 0 } else { 10 };
        match unsafe { WaitForSingleObject(process.as_raw_handle(), wait) } {
            WAIT_OBJECT_0 if !progress && captured.code.is_some() => return Ok(captured),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                check(unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) })?;
                captured.code = Some(code);
            }
            WAIT_TIMEOUT => (),
            _ => return Err(io::Error::last_os_error().into()),
        }
    }
}

fn drain_all(
    stdout: &OwnedHandle,
    stderr: &OwnedHandle,
    out: &mut Vec<u8>,
    err: &mut Vec<u8>,
    limit: usize,
) -> io::Result<()> {
    loop {
        let remaining = limit.saturating_sub(out.len() + err.len());
        let out_read = drain(stdout, out, remaining)?;
        let remaining = limit.saturating_sub(out.len() + err.len());
        let err_read = drain(stderr, err, remaining)?;
        if out_read == 0 && err_read == 0 {
            return Ok(());
        }
    }
}

fn drain(pipe: &OwnedHandle, output: &mut Vec<u8>, remaining: usize) -> io::Result<usize> {
    if remaining == 0 {
        return Ok(0);
    }
    let mut available = 0;
    let handle = pipe.as_raw_handle();
    if unsafe {
        PeekNamedPipe(
            handle,
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            return Ok(0);
        }
        return Err(error);
    }
    let mut buffer = [0_u8; 8192];
    let count = (available as usize).min(remaining).min(buffer.len());
    if count == 0 {
        return Ok(0);
    }
    let mut read = 0;
    check(unsafe {
        ReadFile(
            handle,
            buffer.as_mut_ptr(),
            count as u32,
            &mut read,
            null_mut(),
        )
    })?;
    output.extend_from_slice(&buffer[..read as usize]);
    Ok(read as usize)
}

pub(super) fn pipe(inherit_read: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: 1,
        ..Default::default()
    };
    let (mut read, mut write) = (null_mut(), null_mut());
    check(unsafe { CreatePipe(&mut read, &mut write, &security, 0) })?;
    let (read, write) = (owned(read)?, owned(write)?);
    let private = if inherit_read { &write } else { &read };
    check(unsafe { SetHandleInformation(private.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) })?;
    Ok((read, write))
}

#[cfg(test)]
thread_local! {
    pub(super) static QUERY_ONLY_CLEANUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Debug)]
pub(super) struct Job {
    pub(super) handle: OwnedHandle,
}

impl Job {
    pub(super) fn new() -> Result<Self> {
        let handle = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = 32;
        check(unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        })?;
        Ok(Self { handle })
    }

    pub(super) fn process_ids(&self) -> Vec<u32> {
        use windows_sys::Win32::System::JobObjects::JobObjectBasicProcessIdList;

        #[repr(C)]
        #[derive(Default)]
        struct ProcessList {
            assigned: u32,
            listed: u32,
            ids: [usize; 32],
        }

        let mut list = ProcessList::default();
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicProcessIdList,
                (&raw mut list).cast(),
                size_of::<ProcessList>() as u32,
                null_mut(),
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        list.ids[..list.listed as usize]
            .iter()
            .filter_map(|&id| u32::try_from(id).ok())
            .collect()
    }

    #[cfg(test)]
    fn query_only(self) -> Self {
        use windows_sys::Win32::{
            Foundation::DuplicateHandle,
            System::{SystemServices::JOB_OBJECT_QUERY, Threading::GetCurrentProcess},
        };
        let mut handle = null_mut();
        unsafe {
            let process = GetCurrentProcess();
            check(DuplicateHandle(
                process,
                self.handle.as_raw_handle(),
                process,
                &mut handle,
                JOB_OBJECT_QUERY,
                0,
                0,
            ))
            .unwrap();
        }
        Self {
            handle: owned(handle).unwrap(),
        }
    }

    pub(super) fn is_empty(&self) -> io::Result<bool> {
        let mut state = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        check(unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut state).cast(),
                size_of_val(&state) as u32,
                null_mut(),
            )
        })?;
        Ok(state.ActiveProcesses == 0)
    }

    pub(super) fn terminate(&self) -> io::Result<()> {
        check(unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) })
    }

    pub(super) fn finish(self) -> Result<()> {
        if self.terminate().is_err() {
            return Err(Error::Cleanup(Some(self)));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.is_empty() {
                Ok(true) => return Ok(()),
                Ok(false) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                _ => return Err(Error::Cleanup(Some(self))),
            }
        }
    }
}

pub(super) struct Attributes(Vec<usize>);

impl Attributes {
    pub(super) fn new(count: u32) -> io::Result<Self> {
        let mut len = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut len);
        }
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0_usize; len.div_ceil(size_of::<usize>())];
        check(unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &mut len)
        })?;
        Ok(Self(storage))
    }

    pub(super) fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    pub(super) unsafe fn add<T>(&mut self, attribute: u32, value: &T) -> io::Result<()> {
        unsafe { self.add_raw(attribute, (value as *const T).cast(), size_of::<T>()) }
    }

    pub(super) unsafe fn add_raw(
        &mut self,
        attribute: u32,
        value: *const std::ffi::c_void,
        size: usize,
    ) -> io::Result<()> {
        check(unsafe {
            UpdateProcThreadAttribute(
                self.raw(),
                0,
                attribute as usize,
                value,
                size,
                null_mut(),
                null_mut(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.raw());
        }
    }
}

pub(super) fn check(status: i32) -> io::Result<()> {
    if status == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}
