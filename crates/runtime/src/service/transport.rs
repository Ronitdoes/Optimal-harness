use std::io;

#[cfg(windows)]
mod platform {
    use std::{
        ffi::OsStr,
        io,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr::null_mut,
        sync::Arc,
    };
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::{
            Pipes::GetNamedPipeServerProcessId,
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            },
        },
    };

    struct SecurityDescriptor(HANDLE);
    // Windows security descriptors returned by ConvertStringSecurityDescriptorToSecurityDescriptorW
    // are immutable after creation and only read by CreateNamedPipeW.
    unsafe impl Send for SecurityDescriptor {}
    unsafe impl Sync for SecurityDescriptor {}
    impl Drop for SecurityDescriptor {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    #[derive(Clone)]
    pub struct Endpoint {
        name: String,
        user: String,
        descriptor: Arc<SecurityDescriptor>,
    }

    impl std::fmt::Debug for Endpoint {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Endpoint")
                .field("name", &self.name)
                .field("user", &self.user)
                .finish()
        }
    }

    pub type Client = NamedPipeClient;
    pub type Peer = NamedPipeServer;

    impl Endpoint {
        pub fn pipe_name(&self) -> &str {
            &self.name
        }

        pub(super) fn new(instance: &str) -> io::Result<Self> {
            let user = user_sid(unsafe { GetCurrentProcess() })?;
            let name = format!(r"\\.\pipe\optimal-v1-{user}-{instance}");
            let rules = wide(format!("D:P(A;;GA;;;{})", user));
            let mut descriptor = null_mut();
            check(unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    rules.as_ptr(),
                    1,
                    &mut descriptor,
                    null_mut(),
                )
            })?;
            Ok(Self {
                name,
                user,
                descriptor: Arc::new(SecurityDescriptor(descriptor.cast())),
            })
        }

        pub async fn connect(&self) -> io::Result<Client> {
            let pipe = ClientOptions::new().open(&self.name)?;
            let process = server_process(&pipe, PROCESS_QUERY_LIMITED_INFORMATION)?;
            if user_sid(process.as_raw_handle())? != self.user {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the IPC server belongs to another user",
                ));
            }
            Ok(pipe)
        }

        pub fn bind(&self) -> io::Result<Listener> {
            Ok(Listener {
                next: self.pipe(true)?,
                endpoint: self.clone(),
            })
        }

        fn pipe(&self, first: bool) -> io::Result<NamedPipeServer> {
            let mut attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.descriptor.0.cast(),
                bInheritHandle: 0,
            };
            // CreateNamedPipe copies the descriptor during this call.
            unsafe {
                ServerOptions::new()
                    .first_pipe_instance(first)
                    .reject_remote_clients(true)
                    .create_with_security_attributes_raw(&self.name, (&raw mut attributes).cast())
            }
        }
    }

    pub(crate) fn server_exit_handle(pipe: &Client) -> io::Result<OwnedHandle> {
        server_process(pipe, PROCESS_SYNCHRONIZE)
    }

    fn server_process(pipe: &Client, access: u32) -> io::Result<OwnedHandle> {
        let mut pid = 0;
        check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) })?;
        owned(unsafe { OpenProcess(access, 0, pid) })
    }

    pub struct Listener {
        next: NamedPipeServer,
        endpoint: Endpoint,
    }

    impl Listener {
        pub async fn accept(&mut self) -> io::Result<Peer> {
            self.next.connect().await?;
            let next = self.endpoint.pipe(false)?;
            Ok(std::mem::replace(&mut self.next, next))
        }
    }

    struct Local(HANDLE);
    impl Drop for Local {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    fn user_sid(process: HANDLE) -> io::Result<String> {
        let mut token = null_mut();
        check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
        let token = owned(token)?;
        let mut size = 0;
        unsafe {
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
        }
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0_usize; (size as usize).div_ceil(size_of::<usize>())];
        check(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        })?;
        let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        let mut sid = null_mut();
        check(unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) })?;
        let _sid = Local(sid.cast());
        let end = (0..)
            .find(|&index| unsafe { *sid.add(index) == 0 })
            .expect("terminated Windows SID");
        Ok(String::from_utf16_lossy(unsafe {
            std::slice::from_raw_parts(sid, end)
        }))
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
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain([0]).collect()
    }
}

#[cfg(unix)]
mod platform {
    use std::{
        fs::{self, DirBuilder, File, OpenOptions},
        io,
        os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        path::PathBuf,
    };
    use tokio::net::{UnixListener, UnixStream};

    #[derive(Clone, Debug)]
    pub struct Endpoint(PathBuf);
    pub type Client = UnixStream;
    pub type Peer = UnixStream;

    impl Endpoint {
        pub(super) fn new(instance: &str) -> io::Result<Self> {
            let uid = unsafe { libc::geteuid() };
            let root = PathBuf::from(format!("/tmp/optimal-v1-{uid}"));
            match DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
            let meta = fs::symlink_metadata(&root)?;
            if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unsafe local IPC directory",
                ));
            }
            Ok(Self(root.join(format!("{instance}.sock"))))
        }

        pub fn pipe_name(&self) -> &str {
            self.0.to_str().expect("endpoint consists of ASCII fields")
        }

        pub async fn connect(&self) -> io::Result<Client> {
            UnixStream::connect(&self.0).await
        }

        pub fn bind(&self) -> io::Result<Listener> {
            let lock = self.0.with_extension("lock");
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(lock)?;
            lock.try_lock().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "the local service already has an owner",
                )
            })?;
            match fs::symlink_metadata(&self.0) {
                Ok(meta) if meta.file_type().is_socket() => fs::remove_file(&self.0)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "the local socket path is occupied",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            let listener = UnixListener::bind(&self.0)?;
            fs::set_permissions(&self.0, fs::Permissions::from_mode(0o600))?;
            Ok(Listener {
                listener,
                path: self.0.clone(),
                _lock: lock,
            })
        }
    }

    pub struct Listener {
        listener: UnixListener,
        path: PathBuf,
        _lock: File,
    }

    impl Listener {
        pub async fn accept(&mut self) -> io::Result<Peer> {
            Ok(self.listener.accept().await?.0)
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    #[tokio::test]
    async fn private_socket_recovers_stale_endpoint_and_preserves_other_files() {
        let endpoint = Endpoint::for_user(&format!("socket-test-{}", std::process::id())).unwrap();
        let directory = fs::symlink_metadata(endpoint.0.parent().unwrap()).unwrap();
        assert_eq!(directory.uid(), unsafe { libc::geteuid() });
        assert_eq!(directory.mode() & 0o077, 0);
        // Simulate a crashed listener leaving a socket inode behind.
        drop(UnixListener::bind(&endpoint.0).unwrap());
        let mut listener = endpoint.bind().unwrap();
        let meta = fs::symlink_metadata(&endpoint.0).unwrap();
        assert!(meta.file_type().is_socket());
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(
            endpoint.bind().err().unwrap().kind(),
            io::ErrorKind::AddrInUse
        );
        let (_client, _peer) = tokio::try_join!(endpoint.connect(), listener.accept()).unwrap();
        drop(listener);
        assert!(!endpoint.0.exists());
        File::create_new(&endpoint.0).unwrap();
        assert_eq!(
            endpoint.bind().err().unwrap().kind(),
            io::ErrorKind::AddrInUse
        );
        assert!(endpoint.0.is_file());
        fs::remove_file(&endpoint.0).unwrap();
    }
}

#[cfg(windows)]
pub(crate) use platform::server_exit_handle;
pub use platform::{Client, Endpoint};

impl Endpoint {
    pub fn for_user(instance: &str) -> io::Result<Self> {
        if instance.is_empty()
            || instance.len() > 32
            || !instance
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid local service instance name",
            ));
        }
        Self::new(instance)
    }
}
