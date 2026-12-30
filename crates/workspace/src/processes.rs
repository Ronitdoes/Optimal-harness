use super::{
    Error, Result, runner,
    runner::{Arguments, Job, ShellInvocation},
};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString, c_void},
    fs::File,
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_LISTEN, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
        MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    System::{
        Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON},
        Threading::{
            CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, OpenProcess,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, STARTF_USESTDHANDLES,
            STARTUPINFOEXW, WaitForSingleObject,
        },
    },
};

const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
const MAX_SESSIONS: usize = 32;
const MAX_RETAINED_SESSIONS: usize = 64;
pub(super) const DEFAULT_LOG_BYTES: usize = 8 * 1024;
pub(super) const MAX_LOG_PAGE_BYTES: usize = 32 * 1024;

#[derive(Clone, Default)]
pub struct ProcessRegistry(Arc<ProcessRegistryInner>);

#[derive(Default)]
struct ProcessRegistryInner {
    next_id: AtomicU64,
    sessions: Mutex<BTreeMap<String, Arc<ProcessSession>>>,
}

impl Drop for ProcessRegistryInner {
    fn drop(&mut self) {
        let sessions: Vec<_> = self
            .sessions
            .lock()
            .expect("process registry")
            .values()
            .cloned()
            .collect();
        for session in sessions {
            let _ = session.stop();
        }
    }
}

struct ConPtyHandle(HPCON);

unsafe impl Send for ConPtyHandle {}

impl Drop for ConPtyHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                ClosePseudoConsole(self.0);
            }
        }
    }
}

#[derive(Default)]
struct StreamBuffer {
    bytes: Vec<u8>,
    dropped_bytes: usize,
    unicode: bool,
}

impl StreamBuffer {
    fn new(unicode: bool) -> Self {
        Self {
            bytes: Vec::new(),
            dropped_bytes: 0,
            unicode,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > MAX_LOG_BYTES {
            let mut excess = self.bytes.len() - MAX_LOG_BYTES;
            let cut = if self.unicode {
                if excess % 2 == 1 {
                    excess += 1;
                }
                if excess >= self.bytes.len() {
                    self.bytes.len() & !1
                } else {
                    self.bytes[excess..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .position(|&unit| unit == [b'\n', 0])
                        .map_or(excess, |pos| excess + (pos + 1) * 2)
                }
            } else {
                self.bytes[excess..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(excess, |pos| excess + pos + 1)
            };
            self.bytes.drain(..cut);
            self.dropped_bytes += cut;
        }
    }
}

struct SessionState {
    job: Option<Job>,
    process: Option<OwnedHandle>,
    stdin_writer: Option<File>,
    _hpcon: Option<ConPtyHandle>,
    _staged_script: Option<tempfile::TempPath>,
    stdout: StreamBuffer,
    stderr: StreamBuffer,
    top_exit_code: Option<u32>,
    exit_code: Option<u32>,
    unicode: bool,
}

struct ProcessSession {
    id: String,
    command_summary: String,
    cwd: String,
    shell: &'static str,
    pty: bool,
    pid: u32,
    started_at: Instant,
    state: Arc<Mutex<SessionState>>,
}

#[derive(Clone, Copy)]
pub(super) enum LogStream {
    Stdout,
    Stderr,
    Combined,
}

impl LogStream {
    pub(super) fn parse(name: &str) -> Result<Self> {
        match name {
            "stdout" => Ok(Self::Stdout),
            "stderr" => Ok(Self::Stderr),
            "combined" => Ok(Self::Combined),
            _ => Err(Error::InvalidDetail(
                "stream must be stdout, stderr, or combined.",
            )),
        }
    }
}

impl ProcessRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_running(&self) -> bool {
        self.0
            .sessions
            .lock()
            .expect("process registry")
            .values()
            .any(|s| s.is_running())
    }

    pub fn shutdown_all(&self) {
        let sessions: Vec<_> = self
            .0
            .sessions
            .lock()
            .expect("process registry")
            .values()
            .cloned()
            .collect();
        for session in sessions {
            let _ = session.stop();
        }
    }

    pub(super) fn start(
        &self,
        credential_filter: Option<fn(&OsStr) -> bool>,
        work: &Path,
        cwd_label: &str,
        invocation: ShellInvocation<'_>,
        pty: bool,
    ) -> Result<Value> {
        {
            let guard = self.0.sessions.lock().expect("process registry");
            let active = guard.values().filter(|s| s.is_running()).count();
            if active >= MAX_SESSIONS {
                return Err(Error::TreeLimit {
                    path: "bg_process".into(),
                    limit: MAX_SESSIONS,
                });
            }
        }
        let vars = runner::curated_host_vars(env::vars_os(), credential_filter);
        let path_val = vars
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.clone());
        let environment = runner::sorted_environment_block(vars);
        let summary = invocation.summary();
        let shell_name = match &invocation {
            ShellInvocation::Cmd { .. } => "cmd",
            ShellInvocation::PowerShell { pwsh: true, .. } => "pwsh",
            ShellInvocation::PowerShell { pwsh: false, .. } => "powershell",
            ShellInvocation::Argv { .. } => "argv",
        };
        let unicode = !pty && matches!(invocation, ShellInvocation::Cmd { unicode: true, .. });
        let (program, argv, staged) = invocation.resolve(work, path_val.as_deref(), None, pty)?;
        let mut command_line = match (&invocation, &staged) {
            (ShellInvocation::Cmd { unicode, .. }, Some((cmd_path, _))) => {
                runner::command_line(&program, Arguments::Cmd(cmd_path, *unicode))?
            }
            (ShellInvocation::Cmd { command, unicode }, None) => {
                runner::command_line(&program, Arguments::Cmd(command, *unicode))?
            }
            (ShellInvocation::PowerShell { .. }, Some((cmd_path, _))) => {
                runner::command_line(&program, Arguments::Cmd(cmd_path, false))?
            }
            (ShellInvocation::PowerShell { .. } | ShellInvocation::Argv { .. }, _) => {
                runner::command_line(&program, Arguments::Argv(&argv))?
            }
        };

        let job = Job::new()?;
        let (pid, process, stdin_writer, hpcon, stdout_reader, stderr_reader) = if pty {
            launch_conpty(&job, work, &program, &mut command_line, &environment)?
        } else {
            launch_piped(&job, work, &program, &mut command_line, &environment)?
        };
        let staged_script = staged.map(|(_, temp_script)| temp_script);

        let id_num = self.0.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("proc-{id_num}");
        let state = Arc::new(Mutex::new(SessionState {
            job: Some(job),
            process: Some(process),
            stdin_writer: Some(stdin_writer),
            _hpcon: hpcon,
            _staged_script: staged_script,
            stdout: StreamBuffer::new(unicode),
            stderr: StreamBuffer::new(unicode),
            top_exit_code: None,
            exit_code: None,
            unicode,
        }));

        spawn_reader(Arc::clone(&state), stdout_reader, true);
        if let Some(stderr_reader) = stderr_reader {
            spawn_reader(Arc::clone(&state), stderr_reader, false);
        }

        let session = Arc::new(ProcessSession {
            id: id.clone(),
            command_summary: summary,
            cwd: cwd_label.to_owned(),
            shell: shell_name,
            pty,
            pid,
            started_at: Instant::now(),
            state,
        });
        let mut guard = self.0.sessions.lock().expect("process registry");
        guard.insert(id.clone(), Arc::clone(&session));
        if guard.len() > MAX_RETAINED_SESSIONS {
            let mut exited: Vec<(Instant, String)> = guard
                .iter()
                .filter(|(key, s)| *key != &id && !s.is_running())
                .map(|(key, s)| (s.started_at, key.clone()))
                .collect();
            exited.sort_by_key(|(started, _)| *started);
            for (_, old_id) in exited {
                if guard.len() <= MAX_RETAINED_SESSIONS {
                    break;
                }
                guard.remove(&old_id);
            }
        }
        drop(guard);

        Ok(session.summary(&listening_ports_by_pid()))
    }

    pub(super) fn list(&self) -> Value {
        let ports = listening_ports_by_pid();
        let sessions: Vec<_> = self
            .0
            .sessions
            .lock()
            .expect("process registry")
            .values()
            .cloned()
            .collect();
        let items: Vec<_> = sessions.iter().map(|s| s.summary(&ports)).collect();
        json!({ "sessions": items })
    }

    pub(super) fn logs(
        &self,
        session_id: &str,
        stream: LogStream,
        offset: Option<usize>,
        max_bytes: usize,
        pattern: Option<&str>,
    ) -> Result<Value> {
        if !(4..=MAX_LOG_PAGE_BYTES).contains(&max_bytes) {
            return Err(Error::InvalidDetail(
                "max_bytes must be an integer between 4 and 32768.",
            ));
        }
        let regex = pattern
            .map(Regex::new)
            .transpose()
            .map_err(|err| Error::InvalidSearchPattern(err.to_string()))?;
        let session = self.get(session_id)?;
        session.refresh_exit();
        let decode_ps = matches!(session.shell, "powershell" | "pwsh") && !session.pty;
        let strip_esc = session.pty;
        let decode_stdout = |bytes: &[u8], unicode: bool| {
            let text = runner::decode_shell_output(bytes, unicode, false);
            if strip_esc {
                super::output::strip_ansi(&text)
            } else {
                text
            }
        };
        let decode_stderr = |bytes: &[u8], unicode: bool| {
            let text = runner::decode_shell_output(bytes, unicode, false);
            if decode_ps {
                super::output::decode_powershell_stderr(&text)
            } else if strip_esc {
                super::output::strip_ansi(&text)
            } else {
                text
            }
        };
        let state = session.state.lock().expect("process session state");
        let (text, dropped_bytes) = match stream {
            LogStream::Stdout => (
                decode_stdout(&state.stdout.bytes, state.unicode),
                state.stdout.dropped_bytes,
            ),
            LogStream::Stderr => (
                decode_stderr(&state.stderr.bytes, state.unicode),
                state.stderr.dropped_bytes,
            ),
            LogStream::Combined => {
                let out = decode_stdout(&state.stdout.bytes, state.unicode);
                let err = decode_stderr(&state.stderr.bytes, state.unicode);
                let combined = if err.is_empty() {
                    out
                } else if out.is_empty() {
                    err
                } else {
                    format!("{out}\n--- stderr ---\n{err}")
                };
                (
                    combined,
                    state.stdout.dropped_bytes + state.stderr.dropped_bytes,
                )
            }
        };
        let status = if state.exit_code.is_some() {
            "exited"
        } else {
            "running"
        };
        let exit_code = state.exit_code;
        drop(state);

        if let Some(regex) = regex {
            let mut matches = Vec::new();
            let mut bytes = 0usize;
            let mut truncated = false;
            for (idx, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    let entry = format!("{}:{line}", idx + 1);
                    bytes += entry.len() + 1;
                    if bytes > max_bytes {
                        truncated = true;
                        break;
                    }
                    matches.push(entry);
                }
            }
            return Ok(json!({
                "session_id": session.id,
                "status": status,
                "exit_code": exit_code,
                "matches": matches,
                "truncated": truncated,
                "total_bytes": text.len(),
                "dropped_bytes": dropped_bytes,
            }));
        }

        let start = match offset {
            Some(off) => {
                if off > text.len() || !text.is_char_boundary(off) {
                    return Err(Error::InvalidDetail(
                        "offset must be a valid UTF-8 byte boundary within the retained log.",
                    ));
                }
                off
            }
            None => text.ceil_char_boundary(text.len().saturating_sub(max_bytes)),
        };
        let end = text.floor_char_boundary(start.saturating_add(max_bytes));
        let mut response = json!({
            "session_id": session.id,
            "status": status,
            "exit_code": exit_code,
            "text": &text[start..end],
            "offset": start,
            "next_offset": (end < text.len()).then_some(end),
            "total_bytes": text.len(),
            "dropped_bytes": dropped_bytes,
            "tail_truncated": offset.is_none() && start > 0,
        });
        if offset.is_none() && start > 0 {
            response["omitted_prefix_bytes"] = json!(start);
        }
        Ok(response)
    }

    pub(super) fn write(
        &self,
        session_id: &str,
        input: &str,
        append_newline: bool,
    ) -> Result<Value> {
        let session = self.get(session_id)?;
        session.refresh_exit();
        let mut state = session.state.lock().expect("process session state");
        if state.exit_code.is_some() {
            return Err(Error::scope(
                None,
                format!("process session '{session_id}' has already exited"),
            ));
        }
        let writer = state.stdin_writer.as_mut().ok_or_else(|| {
            Error::scope(None, format!("stdin is closed for session '{session_id}'"))
        })?;
        writer.write_all(input.as_bytes())?;
        if append_newline {
            writer.write_all(if session.pty { b"\r" } else { b"\n" })?;
        }
        writer.flush()?;
        Ok(json!({
            "session_id": session.id,
            "written_bytes": input.len() + usize::from(append_newline),
        }))
    }

    pub(super) fn stop(&self, session_id: &str) -> Result<Value> {
        let session = self.get(session_id)?;
        if session.pid == std::process::id() {
            return Err(Error::scope(
                None,
                "refusing to terminate the host runner process",
            ));
        }
        session.refresh_exit();
        let already_exited = session
            .state
            .lock()
            .expect("process session state")
            .exit_code
            .is_some();
        let exit_code = session.stop()?;
        let tail = self
            .logs(session_id, LogStream::Combined, None, 2048, None)
            .ok()
            .and_then(|v| v["text"].as_str().map(str::to_owned))
            .unwrap_or_default();
        Ok(json!({
            "session_id": session.id,
            "status": "exited",
            "exit_code": exit_code,
            "stopped": true,
            "already_exited": already_exited,
            "log_tail": tail,
        }))
    }

    pub(super) fn port_owner(&self, port: u16) -> Value {
        let sessions: Vec<_> = self
            .0
            .sessions
            .lock()
            .expect("process registry")
            .values()
            .cloned()
            .collect();
        let mut session_pids: BTreeMap<u32, String> = BTreeMap::new();
        for session in &sessions {
            session.refresh_exit();
            for pid in session.all_pids() {
                session_pids.insert(pid, session.id.clone());
            }
        }
        let mut owners = Vec::new();
        let mut seen = BTreeSet::new();
        for (pid, ports) in listening_ports_by_pid() {
            if ports.contains(&port) && seen.insert(pid) {
                owners.push(json!({
                    "pid": pid,
                    "process_name": process_image_name(pid),
                    "session_id": session_pids.get(&pid),
                    "is_host_runner": pid == std::process::id(),
                }));
            }
        }
        json!({
            "port": port,
            "in_use": !owners.is_empty(),
            "owners": owners,
        })
    }

    pub(super) fn snapshot_exit(&self, session_id: &str) -> Result<Option<(Option<u32>, String)>> {
        let session = self.get(session_id)?;
        session.refresh_exit();
        let exited = {
            let state = session.state.lock().expect("process session state");
            state.exit_code
        };
        if let Some(code) = exited {
            let tail = self
                .logs(session_id, LogStream::Combined, None, 2048, None)
                .ok()
                .and_then(|v| v["text"].as_str().map(str::to_owned))
                .unwrap_or_default();
            Ok(Some((Some(code), tail)))
        } else {
            Ok(None)
        }
    }

    pub(super) fn snapshot_log_match(
        &self,
        session_id: &str,
        stream: &str,
        regex: &Regex,
    ) -> Result<(Option<Option<u32>>, Vec<String>, String)> {
        let parsed = LogStream::parse(stream)?;
        let session = self.get(session_id)?;
        session.refresh_exit();
        let decode_ps = matches!(session.shell, "powershell" | "pwsh") && !session.pty;
        let strip_esc = session.pty;
        let decode_stdout = |bytes: &[u8], unicode: bool| {
            let text = runner::decode_shell_output(bytes, unicode, false);
            if strip_esc {
                super::output::strip_ansi(&text)
            } else {
                text
            }
        };
        let decode_stderr = |bytes: &[u8], unicode: bool| {
            let text = runner::decode_shell_output(bytes, unicode, false);
            if decode_ps {
                super::output::decode_powershell_stderr(&text)
            } else if strip_esc {
                super::output::strip_ansi(&text)
            } else {
                text
            }
        };
        let state = session.state.lock().expect("process session state");
        let exited = state.exit_code.map(Some);
        let text = match parsed {
            LogStream::Stdout => decode_stdout(&state.stdout.bytes, state.unicode),
            LogStream::Stderr => decode_stderr(&state.stderr.bytes, state.unicode),
            LogStream::Combined => {
                let out = decode_stdout(&state.stdout.bytes, state.unicode);
                let err = decode_stderr(&state.stderr.bytes, state.unicode);
                if err.is_empty() {
                    out
                } else if out.is_empty() {
                    err
                } else {
                    format!("{out}\n--- stderr ---\n{err}")
                }
            }
        };
        drop(state);
        let mut matches = Vec::new();
        let mut bytes = 0usize;
        for (idx, line) in text.lines().enumerate() {
            if regex.is_match(line) {
                let entry = format!("{}:{line}", idx + 1);
                bytes += entry.len() + 1;
                if bytes > 4096 {
                    break;
                }
                matches.push(entry);
            }
        }
        let start = text.ceil_char_boundary(text.len().saturating_sub(2048));
        Ok((exited, matches, text[start..].to_owned()))
    }

    fn get(&self, session_id: &str) -> Result<Arc<ProcessSession>> {
        self.0
            .sessions
            .lock()
            .expect("process registry")
            .get(session_id)
            .cloned()
            .ok_or_else(|| Error::SessionNotFound(session_id.to_owned()))
    }
}

impl ProcessSession {
    fn is_running(&self) -> bool {
        self.refresh_exit();
        self.state
            .lock()
            .expect("process session state")
            .exit_code
            .is_none()
    }

    fn all_pids(&self) -> Vec<u32> {
        let state = self.state.lock().expect("process session state");
        let mut pids = state.job.as_ref().map_or_else(Vec::new, Job::process_ids);
        if !pids.contains(&self.pid) {
            pids.push(self.pid);
        }
        pids
    }

    fn refresh_exit(&self) {
        let mut state = self.state.lock().expect("process session state");
        if state.exit_code.is_some() {
            return;
        }
        if state.top_exit_code.is_none()
            && let Some(process) = state.process.as_ref()
            && unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0
        {
            let mut code = 0;
            if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } != 0 {
                state.top_exit_code = Some(code);
            } else {
                state.top_exit_code = Some(1);
            }
            state.stdin_writer = None;
            state._staged_script = None;
        }
        if let Some(code) = state.top_exit_code {
            let job_empty = state
                .job
                .as_ref()
                .is_none_or(|job| job.is_empty().unwrap_or(false));
            if job_empty {
                state.exit_code = Some(code);
                state.job = None;
            }
        }
    }

    fn stop(&self) -> Result<Option<u32>> {
        self.refresh_exit();
        let mut state = self.state.lock().expect("process session state");
        state.stdin_writer = None;
        state._hpcon = None;
        state._staged_script = None;
        if let Some(job) = state.job.take() {
            job.finish()?;
        }
        if state.exit_code.is_none()
            && let Some(process) = state.process.as_ref()
        {
            let mut code = 1;
            if unsafe { WaitForSingleObject(process.as_raw_handle(), 1000) } == WAIT_OBJECT_0 {
                unsafe {
                    GetExitCodeProcess(process.as_raw_handle(), &mut code);
                }
            }
            state.exit_code = Some(code);
        }
        Ok(state.exit_code)
    }

    fn summary(&self, ports_by_pid: &BTreeMap<u32, Vec<u16>>) -> Value {
        self.refresh_exit();
        let state = self.state.lock().expect("process session state");
        let pids = state
            .job
            .as_ref()
            .map_or_else(|| vec![self.pid], Job::process_ids);
        let mut ports = BTreeSet::new();
        for pid in pids.iter().copied().chain(std::iter::once(self.pid)) {
            if let Some(list) = ports_by_pid.get(&pid) {
                ports.extend(list.iter().copied());
            }
        }
        json!({
            "session_id": self.id,
            "pid": self.pid,
            "command": self.command_summary,
            "cwd": self.cwd,
            "shell": self.shell,
            "pty": self.pty,
            "status": if state.exit_code.is_some() { "exited" } else { "running" },
            "exit_code": state.exit_code,
            "uptime_ms": u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            "listening_ports": ports.into_iter().collect::<Vec<_>>(),
        })
    }
}

fn spawn_reader(state: Arc<Mutex<SessionState>>, mut reader: File, is_stdout: bool) {
    thread::Builder::new()
        .name("optimal-bg-reader".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = state.lock().expect("process session state");
                        if is_stdout {
                            guard.stdout.push(&buf[..n]);
                        } else {
                            guard.stderr.push(&buf[..n]);
                        }
                    }
                }
            }
        })
        .ok();
}

type LaunchedHandles = (
    u32,
    OwnedHandle,
    File,
    Option<ConPtyHandle>,
    File,
    Option<File>,
);

fn launch_piped(
    job: &Job,
    work: &Path,
    program: &Path,
    command_line: &mut [u16],
    environment: &[u16],
) -> Result<LaunchedHandles> {
    let (stdin_read, stdin_write) = runner::pipe(true)?;
    let (stdout_read, stdout_write) = runner::pipe(false)?;
    let (stderr_read, stderr_write) = runner::pipe(false)?;
    let jobs = [job.handle.as_raw_handle()];
    let inherited = [
        stdin_read.as_raw_handle(),
        stdout_write.as_raw_handle(),
        stderr_write.as_raw_handle(),
    ];
    let mut attributes = runner::Attributes::new(2)?;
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
    runner::check(unsafe {
        CreateProcessW(
            crate::paths::wide(program).as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ptr().cast(),
            crate::paths::wide(work).as_ptr(),
            &startup.StartupInfo,
            &mut process,
        )
    })
    .map_err(Error::Runner)?;
    drop((stdin_read, stdout_write, stderr_write));
    let _thread = runner::owned(process.hThread)?;
    let process_handle = runner::owned(process.hProcess)?;
    Ok((
        process.dwProcessId,
        process_handle,
        File::from(stdin_write),
        None,
        File::from(stdout_read),
        Some(File::from(stderr_read)),
    ))
}

fn launch_conpty(
    job: &Job,
    work: &Path,
    program: &Path,
    command_line: &mut [u16],
    environment: &[u16],
) -> Result<LaunchedHandles> {
    let (in_read, in_write) = runner::pipe(true)?;
    let (out_read, out_write) = runner::pipe(false)?;
    let size = COORD { X: 120, Y: 36 };
    let mut hpcon: HPCON = 0;
    let hr = unsafe {
        CreatePseudoConsole(
            size,
            in_read.as_raw_handle(),
            out_write.as_raw_handle(),
            0,
            &mut hpcon,
        )
    };
    if hr != 0 {
        return Err(Error::Runner(io::Error::from_raw_os_error(hr)));
    }
    let conpty = ConPtyHandle(hpcon);
    let jobs = [job.handle.as_raw_handle()];
    let mut attributes = runner::Attributes::new(2)?;
    unsafe {
        attributes.add_raw(
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
            hpcon as *const c_void,
            size_of::<HPCON>(),
        )?;
        attributes.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.lpAttributeList = attributes.raw();
    let mut process = PROCESS_INFORMATION::default();
    runner::check(unsafe {
        CreateProcessW(
            crate::paths::wide(program).as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ptr().cast(),
            crate::paths::wide(work).as_ptr(),
            &startup.StartupInfo,
            &mut process,
        )
    })
    .map_err(Error::Runner)?;
    drop((in_read, out_write));
    let _thread = runner::owned(process.hThread)?;
    let process_handle = runner::owned(process.hProcess)?;
    Ok((
        process.dwProcessId,
        process_handle,
        File::from(in_write),
        Some(conpty),
        File::from(out_read),
        None,
    ))
}

fn listening_ports_by_pid() -> BTreeMap<u32, Vec<u16>> {
    let mut map: BTreeMap<u32, Vec<u16>> = BTreeMap::new();
    collect_tcp_table_v4(&mut map);
    collect_tcp_table_v6(&mut map);
    for ports in map.values_mut() {
        ports.sort_unstable();
        ports.dedup();
    }
    map
}

fn collect_tcp_table_v4(out: &mut BTreeMap<u32, Vec<u16>>) {
    let mut size = 0u32;
    unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut size,
            0,
            u32::from(AF_INET),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
    }
    if size < size_of::<MIB_TCPTABLE_OWNER_PID>() as u32 {
        return;
    }
    let mut buf = vec![0u8; size as usize];
    let status = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
            u32::from(AF_INET),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if status != 0 {
        return;
    }
    let table = buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
    let count = unsafe { (*table).dwNumEntries } as usize;
    let rows_ptr = unsafe { (&raw const (*table).table).cast::<MIB_TCPROW_OWNER_PID>() };
    let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };
    for row in rows {
        if row.dwState == MIB_TCP_STATE_LISTEN as u32 {
            let port = u16::from_be(row.dwLocalPort as u16);
            out.entry(row.dwOwningPid).or_default().push(port);
        }
    }
}

fn collect_tcp_table_v6(out: &mut BTreeMap<u32, Vec<u16>>) {
    let mut size = 0u32;
    unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut size,
            0,
            u32::from(AF_INET6),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
    }
    if size < size_of::<MIB_TCP6TABLE_OWNER_PID>() as u32 {
        return;
    }
    let mut buf = vec![0u8; size as usize];
    let status = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
            u32::from(AF_INET6),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if status != 0 {
        return;
    }
    let table = buf.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
    let count = unsafe { (*table).dwNumEntries } as usize;
    let rows_ptr = unsafe { (&raw const (*table).table).cast::<MIB_TCP6ROW_OWNER_PID>() };
    let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };
    for row in rows {
        if row.dwState == MIB_TCP_STATE_LISTEN as u32 {
            let port = u16::from_be(row.dwLocalPort as u16);
            out.entry(row.dwOwningPid).or_default().push(port);
        }
    }
}

fn process_image_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    let handle = runner::owned(handle).ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle.as_raw_handle(), 0, buf.as_mut_ptr(), &mut len)
    };
    if ok == 0 || len == 0 {
        return None;
    }
    let full = OsString::from_wide(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16le_stream_buffer_trims_on_even_code_unit_boundaries() {
        let mut buf = StreamBuffer::new(true);
        let mut line = Vec::new();
        for unit in "hello world\n".encode_utf16() {
            line.extend_from_slice(&unit.to_le_bytes());
        }
        let repeats = (MAX_LOG_BYTES / line.len()) + 5;
        let mut payload = Vec::with_capacity(line.len() * repeats);
        for _ in 0..repeats {
            payload.extend_from_slice(&line);
        }
        buf.push(&payload);
        assert!(buf.bytes.len() <= MAX_LOG_BYTES);
        assert_eq!(buf.bytes.len() % 2, 0);
        assert_eq!(buf.dropped_bytes % 2, 0);
        assert!(
            buf.bytes.starts_with(
                &"hello world\n"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>()
            )
        );
    }

    #[test]
    fn session_stays_running_until_job_descendants_exit() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child-started.txt");
        let cmd = format!(
            "start \"\" /b cmd.exe /d /c \"echo READY>{} & ping -n 4 127.0.0.1 >nul\" & exit /b 0",
            marker.display()
        );
        let registry = ProcessRegistry::new();
        let started = registry
            .start(
                None,
                dir.path(),
                ".",
                ShellInvocation::Cmd {
                    command: &cmd,
                    unicode: false,
                },
                false,
            )
            .unwrap();
        let id = started["session_id"].as_str().unwrap().to_owned();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(marker.exists(), "detached child should have started");
        let list = registry.list();
        let entry = list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["session_id"] == id.as_str())
            .unwrap();
        assert_eq!(entry["status"], "running");
        assert!(registry.has_running());
        registry.stop(&id).unwrap();
        assert!(!registry.has_running());
    }
}
