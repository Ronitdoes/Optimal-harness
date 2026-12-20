//! A detached child can leave the process group on macOS, which has no
//! Linux-style subreaper. Pair the EOF witness with an inherited, anonymous
//! file. Only signal a process after matching that exact live inode.
use super::*;
use std::os::unix::fs::MetadataExt;

// Darwin sys/proc_info.h, PROC_PIDFDVNODEINFO.
#[repr(C)]
struct FileInfo {
    open_flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard_flags: u32,
    vnode: libc::vnode_info,
}

pub(super) struct Marker(File);

impl Marker {
    pub(super) fn install(cmd: &mut Command) -> io::Result<Self> {
        let marker = tempfile::tempfile()?;
        let fd = marker.as_raw_fd();
        // The caller holds the anonymous file through spawn and cleanup.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self(marker))
    }

    fn matches(&self, pid: i32, stat: &std::fs::Metadata) -> bool {
        let mut info = std::mem::MaybeUninit::<FileInfo>::uninit();
        let size = std::mem::size_of::<FileInfo>() as i32;
        // SAFETY: libproc fills a fixed-size vnode_fdinfo. Ignore short reads.
        unsafe {
            if libc::proc_pidfdinfo(pid, self.0.as_raw_fd(), 1, info.as_mut_ptr().cast(), size)
                != size
            {
                return false;
            }
            let node = info.assume_init().vnode.vi_stat;
            u64::from(node.vst_dev) == stat.dev() && node.vst_ino == stat.ino()
        }
    }

    pub(super) fn finish(&self, watch: &UnixStream) -> io::Result<()> {
        let end = Instant::now() + Duration::from_secs(2);
        let stat = self.0.metadata()?;
        let mut orphans = vec![0i32; 32768];
        while check_descendants(watch).is_err() {
            if Instant::now() >= end {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // The process group has already exited. launchd adopts its orphans.
            // Never infer ownership from an old PID, a command name or a group.
            let n = unsafe {
                libc::proc_listchildpids(
                    1,
                    orphans.as_mut_ptr().cast(),
                    std::mem::size_of_val(&orphans[..]) as i32,
                )
            };
            for &pid in orphans.iter().take(n.max(0) as usize) {
                if pid > 1 && pid != std::process::id() as i32 && self.matches(pid, &stat) {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
            thread::sleep(TICK);
        }
        Ok(())
    }
}
