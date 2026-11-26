use super::{
    Error, Result,
    paths::{Root, audit_acl, wide},
};
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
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

pub(super) struct Sandbox {
    profile: Profile,
    pub(super) work: PathBuf,
    pub(super) bin: PathBuf,
    temp: PathBuf,
    _guard: Root,
    _directory: tempfile::TempDir,
}

impl Sandbox {
    pub(super) fn new(writable: bool) -> Result<Self> {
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
            fs::create_dir(path)?;
        }
        let profile = Profile::new(directory.path())?;
        profile.grant(directory.path(), "RX")?;
        if writable {
            profile.grant(&work, "M")?;
            profile.grant(&temp, "M")?;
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
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut command_line = Vec::from([b'"' as u16]);
        command_line.extend(program.as_os_str().encode_wide());
        command_line.push(b'"' as u16);
        match arguments {
            Arguments::Argv(args) => {
                for arg in args {
                    command_line.push(b' ' as u16);
                    quote(arg, &mut command_line);
                }
            }
            // cmd.exe has its own /C parsing rules. This tail goes only to cmd inside the job.
            Arguments::Cmd(command) => {
                command_line.extend(" /D /S /C \"".encode_utf16());
                command_line.extend(command.encode_utf16());
                command_line.push(b'"' as u16);
            }
        }
        if command_line.contains(&0) {
            return Err(Error::Invalid);
        }
        const MAX_COMMAND_LINE: usize = 29_999;
        if command_line.len() > MAX_COMMAND_LINE {
            return Err(Error::CommandLineLimit {
                limit: MAX_COMMAND_LINE,
            });
        }
        command_line.push(0);

        let system = system32()?;
        let mut path = self.bin.as_os_str().to_owned();
        path.push(";");
        path.push(&system);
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
            environment
                .iter()
                .map(|(key, value)| (*key, OsString::from(value))),
        );
        let mut block = Vec::new();
        for (key, value) in vars {
            block.extend(key.encode_utf16());
            block.push(b'=' as u16);
            block.extend(wide(value));
        }
        block.push(0);

        let mut job = Job::new()?;
        let (stdout, stdout_write) = pipe(false)?;
        let (stderr, stderr_write) = pipe(false)?;
        let (stdin_read, stdin) = pipe(true)?;
        drop(stdin);
        let process = self.launch(
            &job,
            program,
            &mut command_line,
            &block,
            [&stdin_read, &stdout_write, &stderr_write],
        )?;
        drop((stdin_read, stdout_write, stderr_write));
        let result = capture(&process, &stdout, &stderr, cancellation, timeout, limit);
        job.finish()?;
        result
    }

    fn launch(
        &self,
        job: &Job,
        program: &Path,
        arguments: &mut [u16],
        environment: &[u16],
        [stdin, stdout, stderr]: [&OwnedHandle; 3],
    ) -> Result<OwnedHandle> {
        let capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: self.profile.sid,
            ..Default::default()
        };
        let jobs = [job.handle.as_raw_handle()];
        let inherited = [
            stdin.as_raw_handle(),
            stdout.as_raw_handle(),
            stderr.as_raw_handle(),
        ];
        let mut attributes = Attributes::new(3)?;
        // The values and their handles outlive the attribute list and process creation.
        unsafe {
            attributes.add(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;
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
                environment.as_ptr().cast(),
                wide(&self.work).as_ptr(),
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
    Cmd(&'a str),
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
}

fn capture(
    process: &OwnedHandle,
    stdout: &OwnedHandle,
    stderr: &OwnedHandle,
    cancellation: &CancellationToken,
    timeout: Duration,
    limit: usize,
) -> Result<Captured> {
    let deadline = Instant::now() + timeout;
    let mut captured = Captured {
        stdout: Vec::new(),
        stderr: Vec::new(),
        code: None,
        truncated: false,
    };
    loop {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        let remaining = limit - captured.stdout.len() - captured.stderr.len();
        let read_stdout = drain(stdout, &mut captured.stdout, remaining)?;
        let read_stderr = drain(stderr, &mut captured.stderr, remaining - read_stdout)?;
        if captured.stdout.len() + captured.stderr.len() == limit {
            captured.truncated = true;
            return Ok(captured);
        }
        let progress = read_stdout + read_stderr > 0;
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

    fn grant(&self, path: &Path, rights: &str) -> Result<()> {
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
        let status = Command::new(system32()?.join("icacls.exe"))
            .arg(path)
            .arg("/grant")
            .arg(format!("*{sid}:(OI)(CI)({rights})"))
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(Error::ScopeUnavailable);
        }
        Ok(())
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
