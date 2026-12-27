use super::{Error, Result, Root, ValidatedCall, command, number};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Child, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

type Buffer = Arc<Mutex<Vec<u8>>>;
const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Default, Clone)]
pub struct ProcessRegistry(Arc<Mutex<Jobs>>);
#[derive(Default)]
struct Jobs {
    next: u64,
    sessions: BTreeMap<String, Job>,
}
struct Job {
    supervisor: Child,
    socket: UnixStream,
    pid: u32,
    input: File,
    out: Buffer,
    err: Buffer,
    pty: bool,
    exit: Option<Option<u32>>,
}

fn log_reader(mut file: File) -> Buffer {
    let buffer = Buffer::default();
    let log = buffer.clone();
    thread::spawn(move || {
        let mut block = [0; 8192];
        loop {
            let n = match file.read(&mut block) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(15));
                    continue;
                }
                Err(_) => break,
            };
            let mut bytes = log.lock().unwrap();
            bytes.extend_from_slice(&block[..n]);
            let extra = bytes.len().saturating_sub(LIMIT);
            if extra > 0 {
                bytes.drain(..extra);
            }
        }
    });
    buffer
}

fn channel(pty: bool) -> io::Result<(File, File)> {
    if !pty {
        let (a, b) = UnixStream::pair()?;
        return Ok((File::from(OwnedFd::from(a)), File::from(OwnedFd::from(b))));
    }
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_col: 100,
        ws_row: 30,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        if libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::from_mut(&mut size),
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let pair = (File::from_raw_fd(master), File::from_raw_fd(slave));
        for fd in [master, slave] {
            if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(pair)
    }
}

impl Job {
    fn start(root: &Root, args: Value) -> Result<Self> {
        let dir = root.open(args["path"].as_str().unwrap_or("."), true, false)?;
        let pty = args["pty"].as_bool().unwrap_or(false);
        let (input, child) = channel(pty)?;
        let (errors, child_err) = channel(false)?;
        let stderr = if pty { child.try_clone()? } else { child_err };
        let mut request = serde_json::to_vec(&args).map_err(|_| Error::Invalid)?;
        request.push(b'\n');
        if request.len() > 512 * 1024 {
            return Err(Error::Limit);
        }
        rustix::fs::fcntl_setfl(&input, rustix::fs::OFlags::NONBLOCK)?;
        let (mut supervisor, mut socket) =
            command::start_with(&dir, Stdio::from(child), Stdio::from(stderr))?;
        let ready = (|| -> Result<u32> {
            socket.set_read_timeout(Some(Duration::from_secs(5)))?;
            socket.write_all(&request)?;
            let mut line = String::new();
            BufReader::with_capacity(1, &socket).read_line(&mut line)?;
            line.trim()
                .parse()
                .map_err(|_| Error::Scope("Cannot start background command.".into()))
        })();
        let pid = match ready {
            Ok(pid) => pid,
            Err(err) => {
                drop(socket);
                let _ = supervisor.wait();
                return Err(err);
            }
        };
        let out = log_reader(input.try_clone()?);
        let err = log_reader(errors);
        Ok(Self {
            supervisor,
            socket,
            pid,
            input,
            out,
            err,
            pty,
            exit: None,
        })
    }
    fn refresh(&mut self) -> Result<()> {
        if self.exit.is_none()
            && let Some(status) = self.supervisor.try_wait()?
        {
            if !status.success() {
                return Err(Error::Scope(
                    "Background cleanup could not be confirmed.".into(),
                ));
            }
            let reply: Value = serde_json::from_reader(&self.socket).map_err(|_| Error::Invalid)?;
            self.exit = Some(reply["result"]["exit_code"].as_u64().map(|n| n as u32));
        }
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        let _ = self.socket.shutdown(Shutdown::Write);
        self.supervisor.wait()?;
        self.refresh()
    }
    fn text(&self, stream: &str) -> Result<String> {
        let mut result = String::new();
        for (name, buf) in [("stdout", &self.out), ("stderr", &self.err)] {
            if name == stream || stream == "combined" {
                result.push_str(&String::from_utf8_lossy(
                    &buf.lock().map_err(|_| Error::Busy)?,
                ));
            }
        }
        Ok(result)
    }
    fn summary(&self, id: &str) -> Value {
        json!({"session_id":id,"pid":self.pid,"pty":self.pty,"status":if self.exit.is_some(){"exited"}else{"running"},"exit_code":self.exit.flatten()})
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl ProcessRegistry {
    pub fn has_running(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .sessions
            .values_mut()
            .any(|j| j.refresh().is_err() || j.exit.is_none())
    }
    pub fn shutdown_all(&self) {
        let jobs = std::mem::take(&mut self.0.lock().unwrap().sessions);
        drop(jobs);
    }
    pub(super) fn snapshot_exit(&self, id: &str) -> Result<Option<(Option<u32>, String)>> {
        let mut jobs = self.0.lock().map_err(|_| Error::Busy)?;
        let job = jobs
            .sessions
            .get_mut(id)
            .ok_or_else(|| Error::SessionNotFound(id.to_owned()))?;
        job.refresh()?;
        if let Some(code) = job.exit {
            let text = job.text("combined")?;
            return Ok(Some((
                code,
                text[text.ceil_char_boundary(text.len().saturating_sub(2048))..].to_owned(),
            )));
        }
        Ok(None)
    }

    pub(super) fn snapshot_log_match(
        &self,
        id: &str,
        stream: &str,
        regex: &regex::Regex,
    ) -> Result<(Option<Option<u32>>, Vec<String>, String)> {
        let mut jobs = self.0.lock().map_err(|_| Error::Busy)?;
        let job = jobs
            .sessions
            .get_mut(id)
            .ok_or_else(|| Error::SessionNotFound(id.to_owned()))?;
        job.refresh()?;
        let text = job.text(stream)?;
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
        let tail = text[text.ceil_char_boundary(text.len().saturating_sub(2048))..].to_owned();
        Ok((job.exit, matches, tail))
    }
    pub(super) fn handle(
        &self,
        root: &Root,
        call: &ValidatedCall,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let args = Value::Object(call.arguments().clone());
        let text = |k: &str| args[k].as_str().ok_or(Error::Invalid);
        let mut jobs = self.0.lock().map_err(|_| Error::Busy)?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for job in jobs.sessions.values_mut() {
            job.refresh()?
        }
        let action = text("action")?;
        match action {
            "start" => {
                if jobs.sessions.values().filter(|j| j.exit.is_none()).count() >= 32 {
                    return Err(Error::Limit);
                }
                if jobs.sessions.len() >= 64
                    && let Some(old) = jobs
                        .sessions
                        .iter()
                        .find(|(_, j)| j.exit.is_some())
                        .map(|(id, _)| id.clone())
                {
                    jobs.sessions.remove(&old);
                }
                let job = Job::start(root, args)?;
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                jobs.next += 1;
                let id = format!("bg-{}", jobs.next);
                let result = job.summary(&id);
                jobs.sessions.insert(id, job);
                return Ok(result);
            }
            "list" | "port_owner" => {
                let ports = listeners()?;
                if action == "list" {
                    let sessions: Vec<_> = jobs
                        .sessions
                        .iter()
                        .map(|(id, j)| {
                            let mut info = j.summary(id);
                            info["listening_ports"] = json!(
                                ports
                                    .iter()
                                    .filter_map(|&(pid, port)| (j.exit.is_none() && j.pid == pid)
                                        .then_some(port))
                                    .collect::<Vec<_>>()
                            );
                            info
                        })
                        .collect();
                    return Ok(json!({"sessions":sessions}));
                }
                let port = u16::try_from(number(call, "port", 0)?).map_err(|_| {
                    Error::InvalidDetail("port must be an integer between 1 and 65535.")
                })?;
                if port == 0 {
                    return Err(Error::InvalidDetail(
                        "port must be an integer between 1 and 65535.",
                    ));
                }
                let owners: Vec<_> = ports
                    .iter()
                    .filter(|(_, p)| *p == port)
                    .map(|(pid, _)| {
                        let id = jobs
                            .sessions
                            .iter()
                            .find(|(_, j)| j.exit.is_none() && j.pid == *pid)
                            .map(|(id, _)| id);
                        json!({"pid":pid,"session_id":id,"is_host_runner":*pid==std::process::id()})
                    })
                    .collect();
                return Ok(json!({"port":port,"in_use":!owners.is_empty(),"owners":owners}));
            }
            _ => {}
        }
        let id = text("session_id")?;
        let job = jobs
            .sessions
            .get_mut(id)
            .ok_or_else(|| Error::SessionNotFound(id.to_owned()))?;
        match action {
            "write" if job.exit.is_none() => {
                let mut input = text("input")?.to_string();
                if args["append_newline"] == true {
                    input.push('\n')
                }
                let n = job.input.write(input.as_bytes())?;
                Ok(json!({"session_id":id,"written_bytes":n}))
            }
            "logs" => {
                let stream = args["stream"].as_str().unwrap_or("combined");
                if !matches!(stream, "combined" | "stdout" | "stderr") {
                    return Err(Error::InvalidDetail(
                        "stream must be stdout, stderr, or combined.",
                    ));
                }
                let content = job.text(stream)?;
                let limit = number(call, "max_bytes", 8192)?.clamp(4, 32768);
                let default_tail = args.get("offset").is_none();
                let start = number(
                    call,
                    "offset",
                    content.ceil_char_boundary(content.len().saturating_sub(limit)),
                )?;
                if start > content.len() || !content.is_char_boundary(start) {
                    return Err(Error::InvalidDetail(
                        "offset must be a valid UTF-8 byte boundary within the retained log.",
                    ));
                }
                let end = content.floor_char_boundary(start.saturating_add(limit));
                let tail_truncated = default_tail && start > 0;
                let mut result = json!({"session_id":id,"text":&content[start..end],"next_offset":end,"total_bytes":content.len(),"tail_truncated":tail_truncated});
                if tail_truncated {
                    result["omitted_prefix_bytes"] = json!(start);
                }
                if let Ok(pattern) = text("pattern") {
                    let regex = regex::Regex::new(pattern)
                        .map_err(|err| Error::InvalidSearchPattern(err.to_string()))?;
                    result["matches"] = json!(
                        content[start..end]
                            .lines()
                            .filter(|l| regex.is_match(l))
                            .collect::<Vec<_>>()
                    );
                }
                Ok(result)
            }
            "stop" => {
                let already_exited = job.exit.is_some();
                job.stop()?;
                let mut reply = job.summary(id);
                reply["stopped"] = true.into();
                reply["already_exited"] = already_exited.into();
                Ok(reply)
            }
            _ => Err(Error::InvalidDetail(
                "action must be start, list, logs, write, stop, or port_owner.",
            )),
        }
    }
}

fn listeners() -> Result<Vec<(u32, u16)>> {
    #[cfg(target_os = "macos")]
    let tool = "/usr/sbin/lsof";
    #[cfg(target_os = "linux")]
    let tool = "/usr/bin/lsof";
    let result = std::process::Command::new(tool)
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpn"])
        .env_clear()
        .output()?;
    let mut ports = Vec::new();
    let mut pid = None;
    for line in String::from_utf8_lossy(&result.stdout).lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok()
        }
        if let Some(pid) = pid
            && line.starts_with('n')
            && let Some((_, port)) = line.rsplit_once(':')
            && let Ok(port) = port.parse()
        {
            ports.push((pid, port));
        }
    }
    Ok(ports)
}
