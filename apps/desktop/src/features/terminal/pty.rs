use super::*;

pub(super) trait PtyHandle: Send {
    fn write_input(&mut self, data: &[u8]) -> std::io::Result<()>;
    fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()>;
}

pub(super) enum PtyEvent {
    Output(Vec<u8>),
    Closed(Option<String>),
}

#[cfg(windows)]
mod pty_windows {
    use super::{PtyEvent, PtyHandle, ShellKind};
    use std::{
        ffi::c_void,
        fs::File,
        io::{self, Read, Write},
        os::windows::ffi::OsStrExt,
        os::windows::io::FromRawHandle,
        path::Path,
        ptr,
        sync::mpsc,
        thread,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole},
            Pipes::CreatePipe,
            Threading::{
                CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
                STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
            },
        },
    };

    struct RawHandleGuard(HANDLE);

    impl RawHandleGuard {
        fn new(handle: HANDLE) -> Option<Self> {
            (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Self(handle))
        }
        fn into_raw(self) -> HANDLE {
            let h = self.0;
            std::mem::forget(self);
            h
        }
    }

    impl Drop for RawHandleGuard {
        fn drop(&mut self) {
            if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub(super) struct WinConPty {
        hpcon: HPCON,
        writer: Option<File>,
        process_handle: HANDLE,
        thread_handle: HANDLE,
    }

    unsafe impl Send for WinConPty {}

    impl WinConPty {
        pub(super) fn spawn(
            cwd: &Path,
            shell: ShellKind,
            cols: u16,
            rows: u16,
            events: mpsc::Sender<PtyEvent>,
        ) -> io::Result<Self> {
            let mut in_read: HANDLE = ptr::null_mut();
            let mut in_write: HANDLE = ptr::null_mut();
            let mut out_read: HANDLE = ptr::null_mut();
            let mut out_write: HANDLE = ptr::null_mut();

            if unsafe { CreatePipe(&mut in_read, &mut in_write, ptr::null(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let in_read = RawHandleGuard::new(in_read).ok_or_else(io::Error::last_os_error)?;
            let in_write = RawHandleGuard::new(in_write).ok_or_else(io::Error::last_os_error)?;

            if unsafe { CreatePipe(&mut out_read, &mut out_write, ptr::null(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let out_read = RawHandleGuard::new(out_read).ok_or_else(io::Error::last_os_error)?;
            let out_write = RawHandleGuard::new(out_write).ok_or_else(io::Error::last_os_error)?;

            let size = COORD {
                X: cols.max(1) as i16,
                Y: rows.max(1) as i16,
            };
            let mut hpcon: HPCON = 0;
            let hr = unsafe { CreatePseudoConsole(size, in_read.0, out_write.0, 0, &mut hpcon) };
            if hr != 0 {
                return Err(io::Error::from_raw_os_error(hr));
            }

            let cmd_line = match shell {
                ShellKind::Default => "powershell.exe -NoLogo",
                ShellKind::Cmd => "cmd.exe",
            };
            let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(Some(0)).collect();
            let cwd_wide: Option<Vec<u16>> = cwd
                .is_dir()
                .then(|| cwd.as_os_str().encode_wide().chain(Some(0)).collect());

            let mut attr_size: usize = 0;
            unsafe {
                InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut attr_size);
            }
            let mut attr_buf = vec![0u8; attr_size.max(64)];
            let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    ClosePseudoConsole(hpcon);
                }
                return Err(err);
            }

            if unsafe {
                UpdateProcThreadAttribute(
                    attr_list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    hpcon as *const c_void,
                    std::mem::size_of::<HPCON>(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            } == 0
            {
                let err = io::Error::last_os_error();
                unsafe {
                    DeleteProcThreadAttributeList(attr_list);
                    ClosePseudoConsole(hpcon);
                }
                return Err(err);
            }

            let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.lpAttributeList = attr_list;
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

            let ok = unsafe {
                CreateProcessW(
                    ptr::null(),
                    cmd_wide.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT,
                    ptr::null(),
                    cwd_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
                    &si.StartupInfo,
                    &mut pi,
                )
            };
            unsafe {
                DeleteProcThreadAttributeList(attr_list);
            }
            if ok == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    ClosePseudoConsole(hpcon);
                }
                return Err(err);
            }

            // Close ConPTY's pipe ends held by parent so EOF flows cleanly on child exit.
            drop(in_read);
            drop(out_write);

            let writer = unsafe { File::from_raw_handle(in_write.into_raw()) };
            let mut reader = unsafe { File::from_raw_handle(out_read.into_raw()) };

            thread::Builder::new()
                .name("optimal-conpty-reader".into())
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => {
                                let _ = events.send(PtyEvent::Closed(None));
                                break;
                            }
                            Ok(n) => {
                                if events.send(PtyEvent::Output(buf[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                let _ = events.send(PtyEvent::Closed(Some(err.to_string())));
                                break;
                            }
                        }
                    }
                })
                .map_err(io::Error::other)?;

            Ok(Self {
                hpcon,
                writer: Some(writer),
                process_handle: pi.hProcess,
                thread_handle: pi.hThread,
            })
        }
    }

    impl PtyHandle for WinConPty {
        fn write_input(&mut self, data: &[u8]) -> io::Result<()> {
            if let Some(writer) = &mut self.writer {
                writer.write_all(data)?;
                writer.flush()?;
            }
            Ok(())
        }

        fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
            let size = COORD {
                X: cols.max(1) as i16,
                Y: rows.max(1) as i16,
            };
            let hr = unsafe { ResizePseudoConsole(self.hpcon, size) };
            if hr != 0 {
                return Err(io::Error::from_raw_os_error(hr));
            }
            Ok(())
        }
    }

    impl Drop for WinConPty {
        fn drop(&mut self) {
            self.writer.take();
            unsafe {
                if !self.process_handle.is_null() && self.process_handle != INVALID_HANDLE_VALUE {
                    TerminateProcess(self.process_handle, 0);
                    CloseHandle(self.process_handle);
                }
                if !self.thread_handle.is_null() && self.thread_handle != INVALID_HANDLE_VALUE {
                    CloseHandle(self.thread_handle);
                }
                if self.hpcon != 0 {
                    ClosePseudoConsole(self.hpcon);
                }
            }
        }
    }
}

#[cfg(unix)]
mod pty_unix {
    use super::{PtyEvent, PtyHandle, ShellKind};
    use std::{
        fs::File,
        io::{self, Read, Write},
        os::unix::io::{AsRawFd, FromRawFd, RawFd},
        os::unix::process::CommandExt,
        path::Path,
        process::{Child, Command, Stdio},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
    };

    pub(super) struct UnixPty {
        writer: File,
        child: Child,
        stop: Arc<AtomicBool>,
        reader: Option<thread::JoinHandle<()>>,
    }

    impl UnixPty {
        pub(super) fn spawn(
            cwd: &Path,
            shell: ShellKind,
            cols: u16,
            rows: u16,
            events: mpsc::Sender<PtyEvent>,
        ) -> io::Result<Self> {
            let mut master_fd: RawFd = -1;
            let mut slave_fd: RawFd = -1;
            let mut ws = libc::winsize {
                ws_row: rows.max(1),
                ws_col: cols.max(1),
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let res = unsafe {
                libc::openpty(
                    &mut master_fd,
                    &mut slave_fd,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::from_mut(&mut ws),
                )
            };
            if res != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: openpty returned two distinct owned descriptors.
            let writer = unsafe { File::from_raw_fd(master_fd) };
            let slave = unsafe { File::from_raw_fd(slave_fd) };
            // openpty lacks an O_CLOEXEC argument. Command will duplicate
            // the slave onto stdio. Neither original belongs in the shell.
            for fd in [master_fd, slave_fd] {
                if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let mut reader = writer.try_clone()?;

            let shell_path = match shell {
                ShellKind::Sh => "/bin/sh".to_owned(),
                ShellKind::Default if cfg!(test) => "/bin/sh".to_owned(),
                ShellKind::Default => std::env::var("SHELL")
                    .ok()
                    .filter(|path| Path::new(path).is_absolute())
                    .unwrap_or_else(|| {
                        if Path::new("/bin/zsh").exists() {
                            "/bin/zsh".into()
                        } else {
                            "/bin/bash".into()
                        }
                    }),
            };
            let mut cmd = Command::new(shell_path);
            cmd.current_dir(cwd);
            cmd.stdin(Stdio::from(slave.try_clone()?));
            cmd.stdout(Stdio::from(slave.try_clone()?));
            cmd.stderr(Stdio::from(slave));
            unsafe {
                cmd.pre_exec(move || {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let stop = Arc::new(AtomicBool::new(false));
            let mut pty = Self {
                child: cmd.spawn()?,
                writer,
                stop: stop.clone(),
                reader: None,
            };
            drop(cmd);

            pty.reader = Some(
                thread::Builder::new()
                    .name("optimal-pty-reader".into())
                    .spawn(move || {
                        let mut buf = [0u8; 4096];
                        let mut poll = libc::pollfd {
                            fd: reader.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        while !stop.load(Ordering::Acquire) {
                            // A detached job may keep the slave open after exit.
                            let ready = unsafe { libc::poll(&mut poll, 1, 50) };
                            if ready == 0 {
                                continue;
                            }
                            if ready < 0 {
                                let err = io::Error::last_os_error();
                                if err.kind() == io::ErrorKind::Interrupted {
                                    continue;
                                }
                                let _ = events.send(PtyEvent::Closed(Some(err.to_string())));
                                break;
                            }
                            match reader.read(&mut buf) {
                                Ok(0) => {
                                    let _ = events.send(PtyEvent::Closed(None));
                                    break;
                                }
                                Ok(n) => {
                                    if events.send(PtyEvent::Output(buf[..n].to_vec())).is_err() {
                                        break;
                                    }
                                }
                                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                                Err(err) if err.raw_os_error() == Some(libc::EIO) => {
                                    let _ = events.send(PtyEvent::Closed(None));
                                    break;
                                }
                                Err(err) => {
                                    let _ = events.send(PtyEvent::Closed(Some(err.to_string())));
                                    break;
                                }
                            }
                        }
                    })?,
            );

            Ok(pty)
        }
    }

    impl PtyHandle for UnixPty {
        fn write_input(&mut self, data: &[u8]) -> io::Result<()> {
            self.writer.write_all(data)?;
            self.writer.flush()
        }

        fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
            let ws = libc::winsize {
                ws_row: rows.max(1),
                ws_col: cols.max(1),
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            if unsafe { libc::ioctl(self.writer.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for UnixPty {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            // The shell owns a new session. Job control may have moved the
            // foreground command to a separate group on this terminal.
            let foreground = unsafe { libc::tcgetpgrp(self.writer.as_raw_fd()) };
            if foreground > 1 && unsafe { libc::getsid(foreground) } == self.child.id() as i32 {
                unsafe {
                    libc::kill(-foreground, libc::SIGKILL);
                }
            }
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }

    #[test]
    fn unix_terminal_resizes_exits_and_reaps_on_drop() {
        use std::time::{Duration, Instant};
        let cwd = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut pty = UnixPty::spawn(cwd.path(), ShellKind::Default, 80, 12, tx).unwrap();
        let flags = unsafe { libc::fcntl(pty.writer.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
        pty.resize(91, 17).unwrap();
        pty.write_input(b"stty size; exit\n").unwrap();
        let mut text = String::new();
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match rx
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                PtyEvent::Output(bytes) => text.push_str(&String::from_utf8_lossy(&bytes)),
                PtyEvent::Closed(error) => {
                    assert_eq!(error, None);
                    break;
                }
            }
        }
        assert!(text.contains("17 91"), "{text:?}");
        drop(pty);
        let (tx, rx) = mpsc::channel();
        let pty = UnixPty::spawn(cwd.path(), ShellKind::Default, 80, 12, tx).unwrap();
        let pid = pty.child.id() as i32;
        drop(pty);
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        while rx.try_recv().is_ok() {}
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
}

pub(super) fn spawn_pty(
    cwd: &Path,
    shell: ShellKind,
    cols: u16,
    rows: u16,
    events: mpsc::Sender<PtyEvent>,
) -> std::io::Result<Box<dyn PtyHandle>> {
    #[cfg(windows)]
    {
        Ok(Box::new(pty_windows::WinConPty::spawn(
            cwd, shell, cols, rows, events,
        )?))
    }
    #[cfg(unix)]
    {
        Ok(Box::new(pty_unix::UnixPty::spawn(
            cwd, shell, cols, rows, events,
        )?))
    }
}

pub(super) fn clean_cwd(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}
