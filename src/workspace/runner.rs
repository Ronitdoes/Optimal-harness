use super::{
    Error, Result, SubprocessDeadline,
    paths::{Root, audit_acl, wide},
};
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Globalization::{CP_OEMCP, MultiByteToWideChar},
    Security::{
        Authorization::ConvertSidToStringSidW,
        FreeSid,
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
    },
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
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
            STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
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

    // The Windows job list has a variable-length array. Jobs can hold at most 32 processes.
    #[repr(C)]
    #[derive(Default)]
    struct ProcessList {
        assigned: u32,
        listed: u32,
        ids: [usize; 32],
    }

    let sandbox = Sandbox::new(true).unwrap();
    fs::write(
        sandbox.work.join("hold.cmd"),
        "@echo off\r\nstart \"\" /b cmd.exe /d /c child.cmd\r\n:hold\r\ngoto hold\r\n",
    )
    .unwrap();
    fs::write(
        sandbox.work.join("child.cmd"),
        "@echo off\r\necho ready>child.ready\r\n:hold\r\ngoto hold\r\n",
    )
    .unwrap();
    let program = system32().unwrap().join("cmd.exe");
    let environment = sandbox.environment(&[]).unwrap();
    let mut line = command_line(&program, Arguments::Cmd("hold.cmd", false)).unwrap();
    let (stdin, stdin_write) = pipe(true).unwrap();
    let (_stdout, stdout) = pipe(false).unwrap();
    let (_stderr, stderr) = pipe(false).unwrap();
    drop(stdin_write);
    let job = Job::new().unwrap();
    let shell = Process {
        work: &sandbox.work,
        sid: Some(sandbox.profile.sid),
        environment: &environment,
    }
    .launch(&job, &program, &mut line, [&stdin, &stdout, &stderr])
    .unwrap();
    drop((stdin, stdout, stderr));
    let ready = sandbox.work.join("child.ready");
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
    let copy = sandbox.work.parent().unwrap().to_owned();
    drop(sandbox);
    assert!(!copy.exists());
}

pub(super) struct Sandbox {
    profile: Profile,
    pub(super) work: PathBuf,
    pub(super) bin: PathBuf,
    temp: PathBuf,
    _guard: Root,
    _directory: tempfile::TempDir,
}

impl Sandbox {
    #[cfg(test)]
    pub(super) fn new(writable: bool) -> Result<Self> {
        Self::new_until(
            writable,
            SubprocessDeadline::new(&CancellationToken::new(), Duration::from_secs(45)),
        )
    }

    pub(super) fn new_until(writable: bool, deadline: SubprocessDeadline<'_>) -> Result<Self> {
        let check = || deadline.check(Error::SetupTimeout("creating the command sandbox"));
        check()?;
        let directory = tempfile::Builder::new()
            .prefix("optimal-phase2-")
            .tempdir()?;
        let guard = Root::open(directory.path())?;
        // A concurrently running command must not inherit access to this view.
        audit_acl(guard.root_handle())?;
        let work = directory.path().join("work");
        let bin = directory.path().join("bin");
        let temp = directory.path().join("temp");
        for path in [&work, &bin, &temp] {
            check()?;
            fs::create_dir(path)?;
        }
        check()?;
        let profile = Profile::new(directory.path())?;
        profile.grant(directory.path(), "RX", deadline)?;
        if writable {
            profile.grant(&work, "M", deadline)?;
            profile.grant(&temp, "M", deadline)?;
        }
        Ok(Self {
            profile,
            work,
            bin,
            temp,
            _guard: guard,
            _directory: directory,
        })
    }

    pub(super) fn run(
        &self,
        program: &Path,
        arguments: Arguments<'_>,
        environment: &[(&str, &str)],
        cancellation: &CancellationToken,
        timeout: Duration,
        limit: usize,
    ) -> Result<Captured> {
        let captured = self.run_until(
            program,
            arguments,
            environment,
            SubprocessDeadline::new(cancellation, timeout),
            limit,
        )?;
        match captured.stop {
            Some(CommandStop::Cancelled) => Err(Error::Cancelled),
            Some(CommandStop::Timeout) => Err(Error::Timeout),
            None => Ok(captured),
        }
    }

    pub(super) fn run_until(
        &self,
        program: &Path,
        arguments: Arguments<'_>,
        environment: &[(&str, &str)],
        deadline: SubprocessDeadline<'_>,
        limit: usize,
    ) -> Result<Captured> {
        let environment = self.environment(environment)?;
        let (staged, _guard) = match arguments {
            Arguments::Cmd(command, unicode) => {
                if let Some((cmd_path, guard)) = prepare_cmd_script(command, Some(&self.bin))? {
                    (Some((cmd_path, unicode)), Some(guard))
                } else {
                    (None, None)
                }
            }
            Arguments::Argv(_) => (None, None),
        };
        let arguments = match &staged {
            Some((cmd_path, unicode)) => Arguments::Cmd(cmd_path, *unicode),
            None => arguments,
        };
        Process {
            work: &self.work,
            sid: Some(self.profile.sid),
            environment: &environment,
        }
        .run_until(program, arguments, deadline, limit)
    }

    fn environment(&self, extra: &[(&str, &str)]) -> Result<Vec<u16>> {
        let system = system32()?;
        let path = env::join_paths([&self.bin, &system]).map_err(|_| Error::ScopeUnavailable)?;
        let mut vars: BTreeMap<&str, OsString> = BTreeMap::from([
            ("ComSpec", system.join("cmd.exe").into_os_string()),
            (
                "LOCALAPPDATA",
                env::var_os("LOCALAPPDATA").ok_or(Error::ScopeUnavailable)?,
            ),
            ("PATH", path),
            ("PATHEXT", OsString::from(".COM;.EXE;.BAT;.CMD")),
            (
                "SystemRoot",
                env::var_os("SystemRoot").ok_or(Error::ScopeUnavailable)?,
            ),
            ("TEMP", self.temp.clone().into_os_string()),
            ("TMP", self.temp.clone().into_os_string()),
        ]);
        vars.extend(
            extra
                .iter()
                .map(|(key, value)| (*key, OsString::from(value))),
        );
        Ok(environment_block(vars.iter().map(|(name, value)| {
            (OsStr::new(name), value.as_os_str())
        })))
    }
}

pub(super) fn host_command(
    work: &Path,
    command: &str,
    unicode: bool,
    deadline: SubprocessDeadline<'_>,
    limit: usize,
) -> Result<Captured> {
    let environment = host_environment(env::vars_os());
    let script = prepare_cmd_script(command, None)?;
    let cmd = script.as_ref().map_or(command, |(path, _)| path.as_str());
    Process {
        work,
        sid: None,
        environment: &environment,
    }
    .run_until(
        &system32()?.join("cmd.exe"),
        Arguments::Cmd(cmd, unicode),
        deadline,
        limit,
    )
}

fn prepare_cmd_script(
    command: &str,
    script_dir: Option<&Path>,
) -> Result<Option<(String, tempfile::TempPath)>> {
    if !command.contains(['\r', '\n']) {
        return Ok(None);
    }
    let mut script = String::from("@echo off\r\n");
    for line in command.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        script.push_str(line);
        script.push_str("\r\n");
    }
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
    Ok(Some((quoted, path)))
}

fn host_environment(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<u16> {
    let mut vars: Vec<_> = vars
        .into_iter()
        .filter(|(name, _)| !is_host_secret(name))
        .collect();
    vars.sort_by_cached_key(|(name, _)| name.to_string_lossy().to_uppercase());
    environment_block(
        vars.iter()
            .map(|(name, value)| (name.as_os_str(), value.as_os_str())),
    )
}

fn is_host_secret(name: &OsStr) -> bool {
    let upper = name.to_string_lossy().to_ascii_uppercase();
    is_provider_secret(name)
        || matches!(upper.as_str(), "SSH_AUTH_SOCK" | "SSH_AGENT_PID")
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

fn is_provider_secret(name: &OsStr) -> bool {
    #[cfg(feature = "openrouter")]
    return crate::providers::credential_environment(name);
    #[cfg(not(feature = "openrouter"))]
    name.eq_ignore_ascii_case("OPENROUTER_API_KEY")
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
fn host_environment_filters_credentials_and_keeps_tool_paths() {
    let block = host_environment(
        [
            ("SystemRoot", r"C:\Windows"),
            ("Path", r"C:\Tools"),
            ("OPTIMAL_TEST_ROOT", r"D:\fixture"),
            ("OpenRouter_API_Key", "placeholder"),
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
    );
    assert_eq!(
        String::from_utf16(&block).unwrap(),
        "OPTIMAL_TEST_ROOT=D:\\fixture\0Path=C:\\Tools\0SystemRoot=C:\\Windows\0\0"
    );
}

struct Process<'a> {
    work: &'a Path,
    sid: Option<PSID>,
    environment: &'a [u16],
}

impl Process<'_> {
    fn run_until(
        &self,
        program: &Path,
        arguments: Arguments<'_>,
        deadline: SubprocessDeadline<'_>,
        limit: usize,
    ) -> Result<Captured> {
        let check = || deadline.check(Error::SetupTimeout("starting the command"));
        check()?;
        let mut command_line = command_line(program, arguments)?;
        let mut job = Job::new()?;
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
        let result = capture(&process, &stdout, &stderr, deadline, limit);
        job.finish()?;
        let mut captured = result?;
        if captured.stop.is_some() {
            // The job has stopped writing. Keep the bytes already waiting in the pipes.
            let remaining = limit - captured.stdout.len() - captured.stderr.len();
            let read = drain(&stdout, &mut captured.stdout, remaining)?;
            drain(&stderr, &mut captured.stderr, remaining - read)?;
        }
        Ok(captured)
    }

    fn launch(
        &self,
        job: &Job,
        program: &Path,
        arguments: &mut [u16],
        [stdin, stdout, stderr]: [&OwnedHandle; 3],
    ) -> Result<OwnedHandle> {
        let capabilities = self.sid.map(|sid| SECURITY_CAPABILITIES {
            AppContainerSid: sid,
            ..Default::default()
        });
        let jobs = [job.handle.as_raw_handle()];
        let inherited = [
            stdin.as_raw_handle(),
            stdout.as_raw_handle(),
            stderr.as_raw_handle(),
        ];
        let mut attributes = Attributes::new(if capabilities.is_some() { 3 } else { 2 })?;
        // The values and their handles outlive the attribute list and process creation.
        unsafe {
            if let Some(capabilities) = &capabilities {
                attributes.add(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, capabilities)?;
            }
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
        check(unsafe {
            CreateProcessW(
                wide(program).as_ptr(),
                arguments.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                self.environment.as_ptr().cast(),
                wide(self.work).as_ptr(),
                &startup.StartupInfo,
                &mut process,
            )
        })
        .map_err(Error::Runner)?;
        let _thread = owned(process.hThread)?;
        Ok(owned(process.hProcess)?)
    }
}

pub(super) fn system32() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("SystemRoot").ok_or(Error::ScopeUnavailable)?).join("System32"))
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
        // /S strips the single outer pair. Leave the command tail to cmd's parser.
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
    if unicode {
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
        return text;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => return text.to_owned(),
        Err(error) if truncated && error.error_len().is_none() => {
            return String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned();
        }
        Err(_) => (),
    }
    // The runner bounds the byte count. OEM conversion cannot produce more UTF-16 units than bytes.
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

fn quote(arg: &OsStr, line: &mut Vec<u16>) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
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
}

#[derive(Clone, Copy)]
pub(super) enum CommandStop {
    Cancelled,
    Timeout,
}

fn capture(
    process: &OwnedHandle,
    stdout: &OwnedHandle,
    stderr: &OwnedHandle,
    deadline: SubprocessDeadline<'_>,
    limit: usize,
) -> Result<Captured> {
    let mut captured = Captured {
        stdout: Vec::new(),
        stderr: Vec::new(),
        code: None,
        truncated: false,
        stop: None,
    };
    loop {
        if let Err(error) = deadline.check(Error::Timeout) {
            captured.stop = Some(match error {
                Error::Cancelled => CommandStop::Cancelled,
                _ => CommandStop::Timeout,
            });
            captured.truncated = true;
            captured.code = None;
            return Ok(captured);
        }
        let remaining = limit - captured.stdout.len() - captured.stderr.len();
        let progress = if remaining == 0 {
            let mut overflow = Vec::new();
            if drain(stdout, &mut overflow, 1)? > 0 || drain(stderr, &mut overflow, 1)? > 0 {
                captured.truncated = true;
                return Ok(captured);
            }
            false
        } else {
            let read_stdout = drain(stdout, &mut captured.stdout, remaining)?;
            let read_stderr = drain(stderr, &mut captured.stderr, remaining - read_stdout)?;
            read_stdout + read_stderr > 0
        };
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

fn pipe(inherit_read: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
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

struct Job {
    handle: OwnedHandle,
}

impl Job {
    fn new() -> Result<Self> {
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

    fn finish(&mut self) -> Result<()> {
        let handle = self.handle.as_raw_handle();
        if unsafe { TerminateJobObject(handle, 1) } == 0 {
            return Err(Error::Cleanup);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut state = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            if unsafe {
                QueryInformationJobObject(
                    handle,
                    JobObjectBasicAccountingInformation,
                    (&raw mut state).cast(),
                    size_of_val(&state) as u32,
                    null_mut(),
                )
            } == 0
                || Instant::now() >= deadline
            {
                return Err(Error::Cleanup);
            }
            if state.ActiveProcesses == 0 {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

struct Profile {
    name: Vec<u16>,
    sid: PSID,
}

impl Profile {
    fn new(directory: &Path) -> Result<Self> {
        let label = wide("Optimal restricted command");
        let suffix: String = directory
            .file_name()
            .ok_or(Error::ScopeUnavailable)?
            .to_string_lossy()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        let name = wide(format!("Optimal.{}.{}", std::process::id(), suffix));
        let mut sid = null_mut();
        let status = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                label.as_ptr(),
                label.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
        if status != 0 {
            return Err(Error::Runner(io::Error::from_raw_os_error(status)));
        }
        Ok(Self { name, sid })
    }

    fn grant(&self, path: &Path, rights: &str, deadline: SubprocessDeadline<'_>) -> Result<()> {
        let check_deadline = || deadline.check(Error::SetupTimeout("setting sandbox permissions"));
        check_deadline()?;
        let mut text = null_mut();
        check(unsafe { ConvertSidToStringSidW(self.sid, &mut text) })?;
        let sid = unsafe {
            let len = (0..)
                .find(|&index| *text.add(index) == 0)
                .expect("terminated SID");
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            sid
        };
        let mut child = Command::new(system32()?.join("icacls.exe"))
            .arg(path)
            .arg("/grant")
            .arg(format!("*{sid}:(OI)(CI)({rights})"))
            .env_clear()
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        loop {
            if let Some(status) = child.try_wait().map_err(|_| Error::Cleanup)? {
                check_deadline()?;
                return if status.success() {
                    Ok(())
                } else {
                    Err(Error::ScopeUnavailable)
                };
            }
            if let Err(reason) = check_deadline() {
                let _ = child.kill();
                let cleanup = Instant::now() + Duration::from_secs(5);
                loop {
                    if child.try_wait().map_err(|_| Error::Cleanup)?.is_some() {
                        return Err(reason);
                    }
                    if Instant::now() >= cleanup {
                        return Err(Error::Cleanup);
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        unsafe {
            FreeSid(self.sid);
            DeleteAppContainerProfile(self.name.as_ptr());
        }
    }
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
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

    fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    unsafe fn add<T>(&mut self, attribute: u32, value: &T) -> io::Result<()> {
        check(unsafe {
            UpdateProcThreadAttribute(
                self.raw(),
                0,
                attribute as usize,
                (value as *const T).cast(),
                size_of::<T>(),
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

fn check(status: i32) -> io::Result<()> {
    if status == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // The callers pass newly created handles and transfer ownership once.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}
