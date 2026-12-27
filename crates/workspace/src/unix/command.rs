use super::{Root, ToolFailureCode as Code, ToolOutcome, ValidatedCall, publish};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const CAP: usize = super::output::CAPTURE_LIMIT;
const MAX_FRAME: usize = 512 * 1024;
const TICK: Duration = Duration::from_millis(10);
const GRACE: Duration = Duration::from_secs(3);

pub struct McpProcess {
    child: Option<Child>,
    _lease: File,
}

impl McpProcess {
    pub fn stop(&mut self) -> bool {
        let Some(mut child) = self.child.take() else {
            return true;
        };
        let killed = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) } == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if !killed {
            let _ = child.kill();
        }
        child.wait().is_ok() && killed
    }
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

impl super::RunEditTracker {
    pub fn launch_mcp(
        &self,
        command: &[String],
        environment: &std::collections::BTreeMap<String, String>,
        driver_directory: Option<&std::path::Path>,
        cancel: &CancellationToken,
    ) -> anyhow::Result<(McpProcess, File, File)> {
        let root = self.1.as_ref().ok_or(super::Error::Denied)?;
        let (program, args) = command.split_first().ok_or(super::Error::Invalid)?;
        let lease = publish::wait(cancel, || publish::lease(root))?;
        let exe = std::path::Path::new(program);
        let program = if exe.is_absolute() {
            exe.to_path_buf()
        } else {
            let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(exe))
                .find(|file| {
                    file.is_file()
                        && file
                            .canonicalize()
                            .is_ok_and(|p| !p.starts_with(root.location()))
                })
                .ok_or(super::Error::Denied)?
        };
        let mut child = Command::new(program);
        filtered_environment(&mut child);
        child
            .args(args)
            .envs(environment)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(directory) = driver_directory {
            child.current_dir(directory);
        } else {
            let dir = root.directory.clone();
            unsafe {
                child.pre_exec(move || {
                    if libc::fchdir(dir.as_raw_fd()) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        anyhow::ensure!(!cancel.is_cancelled(), "Cancelled");
        let mut child = child.spawn()?;
        let output = OwnedFd::from(child.stdout.take().expect("piped stdout"));
        let input = OwnedFd::from(child.stdin.take().expect("piped stdin"));
        Ok((
            McpProcess {
                child: Some(child),
                _lease: lease,
            },
            output.into(),
            input.into(),
        ))
    }
}

fn failure(code: Code, message: &str) -> ToolOutcome {
    ToolOutcome::Failed {
        code: Some(code),
        message: message.into(),
    }
}

fn timeout(args: &Value) -> super::Result<Duration> {
    match args.get("timeout_seconds") {
        None => Ok(Duration::from_secs(60)),
        Some(value) => {
            let secs = value
                .as_u64()
                .filter(|s| (1..=600).contains(s))
                .ok_or(super::Error::InvalidTimeout { max_seconds: 600 })?;
            Ok(Duration::from_secs(secs))
        }
    }
}

pub(super) fn execute(
    root: &Root,
    call: &ValidatedCall,
    cancel: &CancellationToken,
) -> ToolOutcome {
    let args = Value::Object(call.arguments().clone());
    let path = args["path"].as_str().unwrap_or(".");
    let dir = match root.open(path, true, false) {
        Ok(file) => file,
        Err(e) => return e.outcome(),
    };
    let acquire = if crate::diagnostics::unix(&args) {
        publish::file_lease
    } else {
        publish::lease
    };
    let lease = match publish::wait(cancel, || acquire(root)) {
        Ok(file) => file,
        Err(e) => return e.outcome(),
    };
    if cancel.is_cancelled() {
        return ToolOutcome::Interrupted { result: None };
    }
    let mut request = args.to_string();
    request.push('\n');
    if request.len() > MAX_FRAME {
        return failure(Code::LimitExceeded, "Command arguments exceed 512 KiB.");
    }
    let Ok((worker, mut socket)) = start(&dir, &lease) else {
        return failure(
            Code::ProgramUnavailable,
            "Could not start the command supervisor.",
        );
    };
    let deadline = match timeout(&args) {
        Ok(value) => value,
        Err(e) => return e.outcome(),
    };
    let response = exchange(&mut socket, request.as_bytes(), deadline, cancel);
    drop(socket);
    finish(worker, lease, response)
}

fn finish(mut worker: Child, lease: File, response: io::Result<ToolOutcome>) -> ToolOutcome {
    let end = Instant::now() + GRACE;
    let status = loop {
        match worker.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < end => thread::sleep(TICK),
            _ => {
                let _ = worker.kill();
                let _ = worker.wait();
                break None;
            }
        }
    };
    if status.is_some_and(|s| s.success())
        && let Ok(outcome) = response
    {
        return outcome;
    }
    std::mem::forget(lease);
    failure(
        Code::CleanupUnconfirmed,
        "Command cleanup could not be confirmed. Writes are locked. Check for surviving processes before restarting Optimal.",
    )
}

fn start(dir: &File, lease: &File) -> io::Result<(Child, UnixStream)> {
    start_with(dir, Stdio::null(), lease.try_clone()?.into())
}

pub(super) fn start_with(
    dir: &File,
    output: Stdio,
    errors: Stdio,
) -> io::Result<(Child, UnixStream)> {
    let (socket, peer) = UnixStream::pair()?;
    socket.set_write_timeout(Some(GRACE))?;
    socket.set_read_timeout(Some(Duration::from_millis(40)))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    filtered_environment(&mut cmd);
    #[cfg(not(test))]
    cmd.arg("--optimal-command-supervisor");
    #[cfg(test)]
    cmd.args([
        "--exact",
        "unix::command::tests::supervisor_entry",
        "--nocapture",
    ])
    .env("OPTIMAL_TEST_WORKER", "1");
    cmd.process_group(0)
        .stdin(OwnedFd::from(peer))
        .stdout(output)
        .stderr(errors);
    let fd = dir.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            if libc::fchdir(fd) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((cmd.spawn()?, socket))
}

fn exchange(
    socket: &mut UnixStream,
    request: &[u8],
    limit: Duration,
    cancel: &CancellationToken,
) -> io::Result<ToolOutcome> {
    socket.write_all(request)?;
    let mut end = Instant::now() + limit + GRACE;
    let mut stopping = false;
    let mut bytes = Vec::new();
    let mut buf = [0; 8192];
    while Instant::now() < end && bytes.len() <= 12 * CAP + MAX_FRAME {
        if !stopping && cancel.is_cancelled() {
            socket.shutdown(Shutdown::Write)?;
            stopping = true;
            end = Instant::now() + GRACE;
        }
        match socket.read(&mut buf) {
            Ok(0) => return Ok(serde_json::from_slice(&bytes)?),
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("missing supervisor response"))
}

pub fn run_command_supervisor() -> io::Result<()> {
    let mut socket = UnixStream::from(rustix::io::fcntl_dupfd_cloexec(io::stdin(), 3)?);
    socket.peer_addr()?;
    let mut line = String::new();
    BufReader::new((&socket).take(MAX_FRAME as u64)).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err(io::Error::other("incomplete request"));
    }
    let args: Value = serde_json::from_str(&line)?;
    socket.set_nonblocking(true)?;
    let outcome = supervise(&socket, &args)?;
    socket.set_nonblocking(false)?;
    socket.set_write_timeout(Some(GRACE))?;
    socket.write_all(&serde_json::to_vec(&outcome)?)
}

fn invocation(args: &Value) -> Command {
    let mut cmd = if let Some(program) = args["program"].as_str() {
        let mut cmd = Command::new(program);
        if let Some(values) = args["args"].as_array() {
            cmd.args(values.iter().filter_map(Value::as_str));
        }
        cmd
    } else {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(args["command"].as_str().unwrap_or_default());
        cmd
    };
    filtered_environment(&mut cmd);
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn filtered_environment(cmd: &mut Command) {
    cmd.env_clear();
    for name in ["HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TMPDIR", "TZ"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .collect::<Vec<_>>();
    if dirs.is_empty() {
        dirs.extend(["/usr/bin".into(), "/bin".into()]);
    }
    cmd.env(
        "PATH",
        std::env::join_paths(dirs).unwrap_or_else(|_| "/usr/bin:/bin".into()),
    );
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    fn drain(&mut self, pipe: &mut impl Read) -> io::Result<bool> {
        let mut buf = [0; 8192];
        for _ in 0..32 {
            match pipe.read(&mut buf) {
                Ok(0) => return Ok(true),
                Ok(n) => {
                    let take = n.min(CAP - self.bytes.len());
                    self.truncated |= take < n;
                    self.bytes.extend_from_slice(&buf[..take]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }
}

fn exited(pid: u32) -> io::Result<bool> {
    unsafe {
        let mut info = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            pid as _,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.si_pid() != 0)
    }
}

#[cfg(target_os = "linux")]
fn children() -> io::Result<Vec<i32>> {
    let mut ids = Vec::new();
    for task in std::fs::read_dir("/proc/self/task")? {
        let list = std::fs::read_to_string(task?.path().join("children"))?;
        for id in list.split_whitespace() {
            ids.push(id.parse::<i32>().map_err(io::Error::other)?);
        }
    }
    Ok(ids)
}

fn cleanup(child: &mut Child) -> io::Result<ExitStatus> {
    let end = Instant::now() + Duration::from_secs(2);
    let group = -(child.id() as i32);
    unsafe {
        libc::kill(group, libc::SIGKILL);
    }
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= end {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(TICK);
    };
    loop {
        #[cfg(target_os = "linux")]
        {
            let rc = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ECHILD) {
                    return Ok(status);
                }
                return Err(err);
            }
            if rc > 0 {
                continue;
            }
            for id in children()? {
                if id > 1 {
                    unsafe {
                        libc::kill(id, libc::SIGKILL);
                    }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        if unsafe { libc::kill(group, 0) } < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return Ok(status);
        }
        if Instant::now() >= end {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(TICK);
    }
}

#[cfg(any(target_os = "macos", test))]
fn watch_descendants(cmd: &mut Command) -> io::Result<UnixStream> {
    let (watch, marker) = UnixStream::pair()?;
    watch.set_nonblocking(true)?;
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(marker.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(watch)
}

#[cfg(any(target_os = "macos", test))]
fn check_descendants(mut watch: &UnixStream) -> io::Result<()> {
    match watch.read(&mut [0]) {
        Ok(0) => Ok(()),
        _ => Err(io::Error::other("a descendant retained the command marker")),
    }
}

#[cfg(target_os = "macos")]
mod darwin;

fn supervise(mut socket: &UnixStream, args: &Value) -> io::Result<ToolOutcome> {
    #[cfg(target_os = "linux")]
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 || children().is_err()
    {
        return Ok(failure(
            Code::ScopeUnavailable,
            "The system cannot track command descendants.",
        ));
    }
    let duration = match timeout(args) {
        Ok(value) => value,
        Err(e) => return Ok(e.outcome()),
    };
    let end = Instant::now() + duration;
    let background = args["action"] == "start";
    let mut cmd = invocation(args);
    if background {
        let data = rustix::io::fcntl_dupfd_cloexec(io::stdout(), 3)?;
        cmd.stdin(data)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
    }
    #[cfg(target_os = "macos")]
    let watch = watch_descendants(&mut cmd)?;
    #[cfg(target_os = "macos")]
    let marker = darwin::Marker::install(&mut cmd)?;
    let Ok(mut child) = cmd.spawn() else {
        return Ok(failure(
            Code::ProgramUnavailable,
            "Unable to start the requested program.",
        ));
    };
    drop(cmd);
    if background {
        let watched = (|| -> io::Result<()> {
            writeln!(socket, "{}", child.id())?;
            loop {
                match socket.read(&mut [0]) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    _ => break,
                }
                if exited(child.id())? {
                    break;
                }
                thread::sleep(TICK);
            }
            Ok(())
        })();
        let status = cleanup(&mut child)?;
        #[cfg(target_os = "macos")]
        marker.finish(&watch)?;
        watched?;
        return Ok(ToolOutcome::Success {
            result: json!({"exit_code":status.code(),"signal":status.signal()}),
        });
    }
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let (mut stdout, mut stderr) = (Capture::default(), Capture::default());
    enum Stop {
        Cancelled,
        Timeout,
        Finished,
    }
    let run = (|| -> io::Result<Stop> {
        rustix::fs::fcntl_setfl(&out, rustix::fs::OFlags::NONBLOCK)?;
        rustix::fs::fcntl_setfl(&err, rustix::fs::OFlags::NONBLOCK)?;
        loop {
            stdout.drain(&mut out)?;
            stderr.drain(&mut err)?;
            match socket.read(&mut [0]) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                _ => return Ok(Stop::Cancelled),
            }
            if exited(child.id())? {
                return Ok(Stop::Finished);
            }
            if Instant::now() >= end {
                return Ok(Stop::Timeout);
            }
            thread::sleep(TICK);
        }
    })();
    let status = cleanup(&mut child)?;
    #[cfg(target_os = "macos")]
    marker.finish(&watch)?;
    let stop = run?;
    if !stdout.drain(&mut out)? || !stderr.drain(&mut err)? {
        return Err(io::Error::other("command streams remain open"));
    }
    let result = json!({
        "exit_code":status.code(), "signal":status.signal(),
        "stdout":String::from_utf8_lossy(&stdout.bytes),
        "stderr":String::from_utf8_lossy(&stderr.bytes),
        "stdout_truncated":stdout.truncated, "stderr_truncated":stderr.truncated,
        "truncated":stdout.truncated || stderr.truncated
    });
    Ok(match stop {
        Stop::Timeout => failure(
            Code::CommandTimeout,
            "Command timed out. Live changes may remain.",
        ),
        Stop::Cancelled => ToolOutcome::Interrupted {
            result: Some(result),
        },
        Stop::Finished => ToolOutcome::Success { result },
    })
}

#[cfg(test)]
mod tests;
