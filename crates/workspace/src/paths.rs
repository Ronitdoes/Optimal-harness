use super::{Error, Result, check_cancel};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
    sync::{Arc, Mutex, Weak},
};
use tokio_util::sync::CancellationToken;
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DIRECTORY_FILE, FILE_LINK_INFORMATION, FILE_NON_DIRECTORY_FILE,
            FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FileLinkInformation,
            NtCreateFile, NtSetInformationFile,
        },
    },
    Win32::{
        Foundation::{
            ERROR_DELETE_PENDING, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, GENERIC_READ,
            GENERIC_WRITE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
            STATUS_DELETE_PENDING, UNICODE_STRING,
        },
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo, FileIdInfo, GetDriveTypeW,
            GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
            GetVolumeInformationByHandleW, SYNCHRONIZE, SetFileInformationByHandle,
        },
        System::{IO::IO_STATUS_BLOCK, WindowsProgramming::DRIVE_FIXED},
    },
};

pub(super) const MAX_FILE: usize = 1024 * 1024;
pub(super) const RECOVERY_PREFIX: &str = ".optimal-recovery-";

#[derive(Clone, Debug)]
pub(super) struct Relative(String);

impl Relative {
    pub(super) fn parse(value: &str) -> Result<Self> {
        if value == "." {
            return Ok(Self(String::new()));
        }
        let value = value.replace('\\', "/");
        if value.encode_utf16().count() > 32760 || !value.split('/').all(safe_component) {
            return Err(Error::Denied);
        }
        Ok(Self(value))
    }

    pub(super) fn text(&self) -> &str {
        if self.0.is_empty() { "." } else { &self.0 }
    }

    pub(super) fn parts(&self) -> impl DoubleEndedIterator<Item = &str> + Clone {
        self.0.split('/').filter(|part| !part.is_empty())
    }

    pub(super) fn child(&self, name: &OsStr) -> Result<Self> {
        let name = name.to_str().ok_or(Error::Denied)?;
        if !safe_component(name) {
            return Err(Error::Denied);
        }
        let len = self.0.len() + usize::from(!self.0.is_empty()) + name.len();
        if len > 32760 {
            return Err(Error::Denied);
        }
        let mut text = String::with_capacity(len);
        if !self.0.is_empty() {
            text.push_str(&self.0);
            if !text.ends_with('/') {
                text.push('/');
            }
        }
        text.push_str(name);
        Ok(Self(text))
    }

    pub(super) fn external(&self) -> bool {
        self.0.as_bytes().get(1) == Some(&b':')
    }

    pub(super) fn absolute(&self, root: &Root) -> PathBuf {
        if self.external() {
            PathBuf::from(format!(r"\\?\{}", self.0.replace('/', "\\")))
        } else {
            let mut out = root.path.clone();
            out.extend(self.parts());
            out
        }
    }

    pub(super) fn key(&self, root: &Root) -> String {
        self.absolute(root).to_string_lossy().to_uppercase()
    }
}

pub(super) fn check_component(part: &str) -> Result<()> {
    if part.is_empty() || part.ends_with(['.', ' ']) {
        return Err(Error::UnsafePath);
    }
    if part.contains(':') {
        return Err(Error::AlternateDataStream);
    }
    if part
        .chars()
        .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return Err(Error::UnsafePath);
    }
    let stem = part.split('.').next().unwrap_or_default().trim_end();
    let bytes = stem.as_bytes();
    if bytes.len() <= 7 {
        if stem.eq_ignore_ascii_case("CON")
            || stem.eq_ignore_ascii_case("PRN")
            || stem.eq_ignore_ascii_case("AUX")
            || stem.eq_ignore_ascii_case("NUL")
            || stem.eq_ignore_ascii_case("CONIN$")
            || stem.eq_ignore_ascii_case("CONOUT$")
        {
            return Err(Error::ReservedDeviceName(part.to_owned()));
        }
        if bytes.len() >= 4
            && (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"))
            && (bytes.len() == 4 && bytes[3].is_ascii_digit()
                || bytes.len() == 5 && matches!(&bytes[3..], [0xc2, 0xb9 | 0xb2 | 0xb3]))
        {
            return Err(Error::ReservedDeviceName(part.to_owned()));
        }
    }
    Ok(())
}

pub(super) fn safe_component(part: &str) -> bool {
    check_component(part).is_ok()
}

fn same_wide(left: &[u16], right: &[u16]) -> bool {
    unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        ) == CSTR_EQUAL
    }
}

pub(super) fn same_name(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return left.eq_ignore_ascii_case(right);
    }
    let left: Vec<_> = left.encode_utf16().collect();
    let right: Vec<_> = right.encode_utf16().collect();
    same_wide(&left, &right)
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct Identity(u64, [u8; 16]);

pub(super) struct Root {
    path: PathBuf,
    pub(super) identity: Identity,
    _ancestors: Vec<File>,
    read_parent: Mutex<Weak<Directory>>,
}

impl Root {
    pub(super) fn resolve(&self, value: &str) -> Result<Relative> {
        if value.is_empty() {
            return Err(Error::Denied);
        }
        let normalized = value.replace('/', "\\");
        let path = Path::new(&normalized);
        let mut absolute = if path.is_absolute() {
            let Some(Component::Prefix(p)) = path.components().next() else {
                return Err(Error::Denied);
            };
            let Prefix::Disk(letter) = p.kind() else {
                return Err(Error::UnsafePath);
            };
            PathBuf::from(format!(r"\\?\{}:\", letter as char))
        } else {
            if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
                return Err(Error::UnsafePath);
            }
            self.path.clone()
        };
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    if !absolute.pop() {
                        return Err(Error::UnsafePath);
                    }
                }
                Component::Normal(name) => match name.to_str() {
                    Some(text) => {
                        check_component(text)?;
                        absolute.push(name);
                    }
                    None => return Err(Error::UnsafePath),
                },
                _ => {}
            }
        }
        if absolute.as_os_str().encode_wide().count() > 32760 {
            return Err(Error::UnsafePath);
        }
        if let Some(local) = self.relative_name(&absolute)? {
            return Ok(Relative(local));
        }
        let text = absolute.to_str().ok_or(Error::UnsafePath)?;
        if unsafe { GetDriveTypeW(wide(&text[..7]).as_ptr()) } != DRIVE_FIXED {
            return Err(Error::UnsafePath);
        }
        Ok(Relative(text[4..].replace('\\', "/")))
    }

    fn anchor(&self, path: &Relative, directory: bool) -> Result<(Root, Relative)> {
        let full = path.absolute(self);
        let mut base = if directory {
            full.as_path()
        } else {
            full.parent().ok_or(Error::Denied)?
        };
        loop {
            match Self::open_verbatim(base.to_owned()) {
                Ok(root) => {
                    let rest = root.relative_name(&full)?.ok_or(Error::Denied)?;
                    return Ok((root, Relative(rest)));
                }
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                    base = base.parent().ok_or(Error::Denied)?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub(super) fn display_name(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
    pub(super) fn relative_name(&self, path: &Path) -> Result<Option<String>> {
        if !self.contains(path) {
            return Ok(None);
        }
        let parts = path
            .components()
            .skip(self.path.components().count())
            .map(|part| part.as_os_str().to_str().ok_or(Error::Denied))
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(parts.join("/")))
    }

    pub(super) fn contains(&self, path: &Path) -> bool {
        self.path.components().count() <= path.components().count()
            && self
                .path
                .components()
                .zip(path.components())
                .all(|(left, right)| {
                    let left = left.as_os_str().to_string_lossy();
                    let right = right.as_os_str().to_string_lossy();
                    same_name(&left, &right)
                })
    }

    pub(super) fn open(path: &Path) -> Result<Self> {
        Self::open_verbatim(fs::canonicalize(path)?)
    }

    pub(super) fn open_verbatim(path: PathBuf) -> Result<Self> {
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return Err(Error::scope(
                None,
                "workspace root must be a local drive path",
            ));
        };
        if !matches!(prefix.kind(), Prefix::VerbatimDisk(_))
            || components.next() != Some(Component::RootDir)
        {
            return Err(Error::scope(
                None,
                "workspace root must be a local NTFS drive",
            ));
        }
        let mut location = PathBuf::from(prefix.as_os_str());
        location.push("\\");
        if unsafe { GetDriveTypeW(wide(&location).as_ptr()) } != DRIVE_FIXED {
            return Err(Error::scope(None, "workspace volume must be a fixed drive"));
        }
        let mut ancestors = vec![open_directory(&location)?];
        for component in components {
            location.push(component.as_os_str());
            ancestors.push(open_directory(&location)?);
        }
        let root = ancestors.last().expect("volume handle");
        let mut filesystem = [0; 32];
        if unsafe {
            GetVolumeInformationByHandleW(
                root.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        } == 0
            || !filesystem.starts_with(&[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0])
        {
            return Err(Error::scope(None, "workspace volume must be NTFS"));
        }
        Ok(Self {
            path,
            identity: identity(root)?,
            _ancestors: ancestors,
            read_parent: Mutex::default(),
        })
    }

    pub(super) fn root_handle(&self) -> &File {
        self._ancestors.last().expect("root handle")
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn directory(&self, path: &Relative) -> Result<Directory> {
        if path.external() {
            let (root, rest) = self.anchor(path, true)?;
            if rest.text() != "." {
                return Err(io::Error::from(io::ErrorKind::NotFound).into());
            }
            return Ok(Directory {
                path: root.path,
                _guards: root._ancestors,
                _parent: None,
            });
        }
        self.pin_dirs(path.parts())
    }

    fn pin_dirs<'a>(&self, parts: impl Iterator<Item = &'a str>) -> Result<Directory> {
        let mut path = self.path.clone();
        let mut guards = Vec::new();
        for part in parts {
            path.push(part);
            guards.push(open_directory(&path)?);
        }
        Ok(Directory {
            path,
            _guards: guards,
            _parent: None,
        })
    }

    pub(super) fn read_target(&self, path: &Relative) -> Result<(Arc<Directory>, PathBuf)> {
        if path.external() || !path.text().contains('/') {
            return self.target(path).map(|(dir, file)| (Arc::new(dir), file));
        }
        let target = path.absolute(self);
        let parent = target.parent().ok_or(Error::Denied)?;
        let mut last = self.read_parent.lock().expect("read parent pin");
        if let Some(pin) = last.upgrade() {
            if pin.path == parent {
                return Ok((pin, target));
            }
            drop(last);
            return self.target(path).map(|(dir, file)| (Arc::new(dir), file));
        }
        let (dir, target) = self.target(path)?;
        let pin = Arc::new(dir);
        *last = Arc::downgrade(&pin);
        Ok((pin, target))
    }

    pub(super) fn target(&self, path: &Relative) -> Result<(Directory, PathBuf)> {
        let mut parts = path.parts();
        let name = parts.next_back().ok_or(Error::Denied)?;
        if path.external() {
            let (root, rest) = self.anchor(path, false)?;
            if rest.parts().count() != 1 {
                return Err(io::Error::from(io::ErrorKind::NotFound).into());
            }
            let target = root.path.join(name);
            return Ok((
                Directory {
                    path: root.path,
                    _guards: root._ancestors,
                    _parent: None,
                },
                target,
            ));
        }
        let parent = self.pin_dirs(parts)?;
        let target = parent.path.join(name);
        Ok((parent, target))
    }

    pub(super) fn create_target(
        &self,
        path: &Relative,
        cancel: &CancellationToken,
    ) -> Result<(CreatedParents, PathBuf)> {
        let mut parts = path.parts();
        let name = parts.next_back().ok_or(Error::Denied)?;
        if path.external() {
            let (root, rest) = self.anchor(path, false)?;
            let (mut created, target) = root.create_target(&rest, cancel)?;
            created.ancestors = root._ancestors;
            return Ok((created, target));
        }
        let mut location = self.path.clone();
        let mut parents = CreatedParents::default();
        let root = open_directory(&location)?;
        if identity(&root)? != self.identity {
            return Err(Error::Conflict);
        }
        parents.guards.push((root, false));
        for part in parts {
            check_cancel(cancel)?;
            let (parent, _) = parents.guards.last().expect("pinned parent");
            let (child, created) = match open_child_directory(parent, part, false) {
                Ok(child) => (child, false),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    match open_child_directory(parent, part, true) {
                        Ok(child) => (child, true),
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            (open_child_directory(parent, part, false)?, false)
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => return Err(error.into()),
            };
            parents.guards.push((child, created));
            location.push(part);
            validate_directory(&parents.guards.last().expect("pinned child").0, &location)?;
        }
        Ok((parents, location.join(name)))
    }

    pub(super) fn file(&self, path: &Relative) -> Result<(Directory, File)> {
        let (parent, file, _) = self.file_with_size(path)?;
        Ok((parent, file))
    }

    pub(super) fn file_with_size(&self, path: &Relative) -> Result<(Directory, File, u64)> {
        let (parent, target) = self.target(path)?;
        let (file, size) = open_file_with_size(&target)?;
        Ok((parent, file, size))
    }

    pub(super) fn editable_file(&self, path: &Relative) -> Result<(Directory, File)> {
        let (parent, target) = self.target(path)?;
        let file = open_child(
            parent.handle(self),
            target.file_name().ok_or(Error::Denied)?,
            GENERIC_READ | GENERIC_WRITE,
            0,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        )
        .map_err(|error| match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_DELETE_PENDING) => {
                Error::FileInUse
            }
            _ => error.into(),
        })?;
        let info = validate_file(&file, &target)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0 {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        }
        Ok((parent, file))
    }

    pub(super) fn verify_edit_target(
        &self,
        parent: &Directory,
        path: &Relative,
        file: &File,
    ) -> Result<()> {
        let name = path.parts().next_back().ok_or(Error::Denied)?;
        let current = open_child(
            parent.handle(self),
            OsStr::new(name),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        )?;
        if identity(&current)? != identity(file)? || info(&current)?.nNumberOfLinks != 1 {
            return Err(Error::RevisionMismatch);
        }
        Ok(())
    }

    pub(super) fn recovery_name(file: &File) -> Result<String> {
        Ok(Self::recovery_name_for_identity(identity(file)?))
    }

    pub(super) fn recovery_name_for_identity(id: Identity) -> String {
        use std::fmt::Write as _;
        let mut name = RECOVERY_PREFIX.to_owned();
        for byte in id.bytes() {
            write!(name, "{byte:02x}").expect("write to string");
        }
        name.push_str(".json");
        name
    }

    pub(super) fn entry_exists(&self, path: &Relative) -> Result<bool> {
        let (parent, target) = match self.target(path) {
            Ok(pair) => pair,
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let Some(name) = target.file_name() else {
            return Err(Error::Denied);
        };
        let parent = parent._guards.last().unwrap_or_else(|| self.root_handle());
        match open_child(
            parent,
            name,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            0,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        ) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn check_recovery(&self, name: &str) -> Result<()> {
        match open_child(
            self.root_handle(),
            OsStr::new(name),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            0,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        ) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err(Error::RecoveryRequired(name.to_owned())),
        }
    }

    pub(super) fn create_recovery(&self, name: &str) -> Result<File> {
        open_child(
            self.root_handle(),
            OsStr::new(name),
            GENERIC_WRITE | DELETE,
            FILE_SHARE_READ,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        )
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                Error::RecoveryRequired(name.to_owned())
            } else {
                error.into()
            }
        })
    }

    pub(super) fn delete_empty_directory(
        &self,
        path: &Relative,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let (parent, target) = self.target(path)?;
        let directory = open_directory_with_access(
            &target,
            GENERIC_READ | DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
        )?;
        check_cancel(cancel)?;
        match self.finish_delete(&parent, &target, directory) {
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                Err(Error::DirectoryNotEmpty)
            }
            result => result,
        }
    }

    pub(super) fn finish_delete(
        &self,
        parent: &Directory,
        target: &Path,
        file: File,
    ) -> Result<bool> {
        let name = target.file_name().ok_or(Error::Denied)?;
        let parent = parent._guards.last().unwrap_or_else(|| self.root_handle());
        set_delete_on_close(&file)?;
        drop(file);
        let pending = open_child(
            parent,
            name,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_OPEN,
            0,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        )
        .is_err_and(|error| error.raw_os_error() == Some(ERROR_DELETE_PENDING as i32));
        Ok(pending)
    }
}

#[derive(Default)]
pub(super) struct CreatedParents {
    ancestors: Vec<File>,
    guards: Vec<(File, bool)>,
    published: bool,
}

impl CreatedParents {
    pub(super) fn stage(&self, name: &OsStr) -> io::Result<File> {
        let (parent, _) = self.guards.last().expect("pinned destination directory");
        open_child(
            parent,
            name,
            GENERIC_READ | GENERIC_WRITE | DELETE,
            FILE_SHARE_READ,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        )
    }

    pub(super) fn open_published(&self, target: &Path) -> Result<File> {
        let (parent, _) = self.guards.last().expect("pinned destination directory");
        optimal_core::perf::FILE_OPENS.add(1);
        let file = open_child(
            parent,
            target.file_name().ok_or(Error::Denied)?,
            GENERIC_READ,
            FILE_SHARE_READ,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        )?;
        validate_file(&file, target)?;
        Ok(file)
    }

    pub(super) fn publish(&mut self, staged: &File, name: &OsStr) -> Result<()> {
        let (parent, _) = self.guards.last().expect("pinned destination directory");
        let name: Vec<_> = name.encode_wide().collect();
        let length = name.len() * size_of::<u16>();
        let header = std::mem::offset_of!(FILE_LINK_INFORMATION, FileName);
        let bytes = (header + length).max(size_of::<FILE_LINK_INFORMATION>());
        let mut buffer = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
        let link = buffer.as_mut_ptr().cast::<FILE_LINK_INFORMATION>();
        let mut status = IO_STATUS_BLOCK::default();
        let result = unsafe {
            (*link).RootDirectory = parent.as_raw_handle();
            (*link).FileNameLength = length as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (&raw mut (*link).FileName).cast(),
                name.len(),
            );
            NtSetInformationFile(
                staged.as_raw_handle(),
                &mut status,
                link.cast(),
                bytes as u32,
                FileLinkInformation,
            )
        };
        if result < 0 {
            let error =
                io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(result) } as i32);
            return Err(if error.kind() == io::ErrorKind::AlreadyExists {
                Error::Conflict
            } else {
                error.into()
            });
        }
        self.published = true;
        Ok(())
    }
}

impl Drop for CreatedParents {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        while let Some((directory, created)) = self.guards.pop() {
            if created {
                remove_name_on_close(&directory);
            }
        }
    }
}

fn open_child_directory(parent: &File, name: &str, create: bool) -> io::Result<File> {
    open_child(
        parent,
        OsStr::new(name),
        GENERIC_READ | if create { DELETE } else { 0 },
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        if create { FILE_CREATE } else { FILE_OPEN },
        FILE_DIRECTORY_FILE,
        OBJ_CASE_INSENSITIVE,
    )
}

fn open_child(
    parent: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    kind: u32,
    attributes: u32,
) -> io::Result<File> {
    let mut component = [0u16; 256];
    let mut long;
    let name = if name.len() <= component.len() {
        let mut len = 0;
        for unit in name.encode_wide() {
            component[len] = unit;
            len += 1;
        }
        &mut component[..len]
    } else {
        long = name.encode_wide().collect::<Vec<_>>();
        long.as_mut_slice()
    };
    let length = u16::try_from(std::mem::size_of_val(name))
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &mut name,
        Attributes: attributes,
        ..Default::default()
    };
    let mut handle = null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status,
            std::ptr::null(),
            0,
            share,
            disposition,
            kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if result < 0 {
        let code = if result == STATUS_DELETE_PENDING {
            ERROR_DELETE_PENDING
        } else {
            unsafe { RtlNtStatusToDosError(result) }
        };
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

pub(super) fn remove_name_on_close(file: &File) {
    let _ = set_delete_on_close(file);
}

pub(super) fn set_delete_on_close(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    let result = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) struct Directory {
    pub(super) path: PathBuf,
    _guards: Vec<File>,
    _parent: Option<std::sync::Arc<Self>>,
}

impl Directory {
    pub(super) fn descend(self: &std::sync::Arc<Self>, root: &Root, name: &str) -> Result<Self> {
        if !safe_component(name) {
            return Err(Error::Denied);
        }
        optimal_core::perf::DIRECTORY_OPENS.add(1);
        let path = self.path.join(name);
        let guard = open_child(
            self.handle(root),
            OsStr::new(name),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        )?;
        let attributes = info(&guard)?.dwFileAttributes;
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Error::Denied);
        }
        if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(Error::NotADirectory);
        }
        if name.contains('~') {
            check_name(&guard, &path)?;
        }
        Ok(Self {
            path,
            _guards: vec![guard],
            _parent: Some(self.clone()),
        })
    }

    pub(super) fn open_child_file(
        &self,
        root: &Root,
        name: &OsStr,
        verify_full_name: bool,
    ) -> Result<(File, u64)> {
        self.open_child_file_with_share(root, name, FILE_SHARE_READ, verify_full_name)
    }

    pub(super) fn open_child_file_shared(
        &self,
        root: &Root,
        name: &OsStr,
        verify_full_name: bool,
    ) -> Result<(File, u64)> {
        self.open_child_file_with_share(
            root,
            name,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            verify_full_name,
        )
    }

    pub(super) fn open_child_file_with_info(
        &self,
        root: &Root,
        name: &OsStr,
        share: u32,
        verify_full_name: bool,
    ) -> Result<(File, BY_HANDLE_FILE_INFORMATION)> {
        optimal_core::perf::FILE_OPENS.add(1);
        let file = match open_child(
            self.handle(root),
            name,
            GENERIC_READ,
            share,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        ) {
            Ok(file) => file,
            Err(error)
                if error.raw_os_error().is_some_and(|code| {
                    matches!(
                        code as u32,
                        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_DELETE_PENDING
                    )
                }) =>
            {
                return Err(Error::FileInUse);
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                if let Ok(meta) = fs::symlink_metadata(self.path.join(name)) {
                    if std::os::windows::fs::MetadataExt::file_attributes(&meta)
                        & FILE_ATTRIBUTE_REPARSE_POINT
                        != 0
                    {
                        return Err(Error::Denied);
                    }
                    if meta.is_dir() {
                        return Err(Error::IsADirectory);
                    }
                }
                return Err(error.into());
            }
            Err(error) => return Err(error.into()),
        };
        let info = info(&file)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return Err(Error::IsADirectory);
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Error::Denied);
        }
        if info.nNumberOfLinks != 1 {
            return Err(Error::HardLink);
        }
        if verify_full_name || name.to_str().is_none_or(|s| s.contains('~')) {
            check_name(&file, &self.path.join(name))?;
        }
        Ok((file, info))
    }

    fn open_child_file_with_share(
        &self,
        root: &Root,
        name: &OsStr,
        share: u32,
        verify_full_name: bool,
    ) -> Result<(File, u64)> {
        let (file, info) = self.open_child_file_with_info(root, name, share, verify_full_name)?;
        let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        Ok((file, size))
    }

    pub(super) fn verify_child_name(&self, file: &File, name: &OsStr) -> Result<()> {
        check_name(file, &self.path.join(name))
    }

    pub(super) fn command_path(&self) -> PathBuf {
        PathBuf::from(std::ffi::OsString::from_wide(
            &self
                .path
                .as_os_str()
                .encode_wide()
                .skip(4)
                .collect::<Vec<_>>(),
        ))
    }

    fn handle<'a>(&'a self, root: &'a Root) -> &'a File {
        self._guards.last().unwrap_or_else(|| root.root_handle())
    }
}

pub(super) fn validate_listing(path: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    validate_file(&file, path).map(|_| ())
}

pub(super) fn open_file(path: &Path) -> Result<File> {
    open_file_with_size(path).map(|(file, _)| file)
}

pub(super) fn open_file_with_size(path: &Path) -> Result<(File, u64)> {
    let (file, info) = open_file_with_access(path, GENERIC_READ)?;
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    Ok((file, size))
}

pub(super) fn open_deletable_file(path: &Path) -> Result<File> {
    let (file, info) = open_file_with_access(path, GENERIC_READ | DELETE)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
    }
    Ok(file)
}

pub(super) fn open_file_with_access(
    path: &Path,
    access: u32,
) -> Result<(File, BY_HANDLE_FILE_INFORMATION)> {
    optimal_core::perf::FILE_OPENS.add(1);
    let file = match OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(error)
            if error.raw_os_error().is_some_and(|code| {
                matches!(
                    code as u32,
                    ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_DELETE_PENDING
                )
            }) =>
        {
            return Err(Error::FileInUse);
        }
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            if let Ok(meta) = fs::symlink_metadata(path) {
                if std::os::windows::fs::MetadataExt::file_attributes(&meta)
                    & FILE_ATTRIBUTE_REPARSE_POINT
                    != 0
                {
                    return Err(Error::Denied);
                }
                if meta.is_dir() {
                    return Err(Error::IsADirectory);
                }
            }
            return Err(error.into());
        }
        Err(error) => return Err(error.into()),
    };
    let info = validate_file(&file, path)?;
    Ok((file, info))
}

fn validate_file(file: &File, path: &Path) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let info = info(file)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(Error::IsADirectory);
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Error::Denied);
    }
    if info.nNumberOfLinks != 1 {
        return Err(Error::HardLink);
    }
    check_name(file, path)?;
    Ok(info)
}

pub(super) fn open_directory(path: &Path) -> Result<File> {
    open_directory_with_access(
        path,
        GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
    )
}

fn open_directory_with_access(path: &Path, access: u32, share: u32) -> Result<File> {
    optimal_core::perf::DIRECTORY_OPENS.add(1);
    let file = OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    validate_directory(&file, path)?;
    Ok(file)
}

fn validate_directory(file: &File, path: &Path) -> Result<()> {
    let attributes = info(file)?.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Error::Denied);
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(Error::NotADirectory);
    }
    check_name(file, path)
}

fn check_name(file: &File, expected: &Path) -> Result<()> {
    thread_local! {
        static NAME_BUFFER: std::cell::RefCell<Vec<u16>> = std::cell::RefCell::new(vec![0; 32768]);
    }
    NAME_BUFFER.with_borrow_mut(|buffer| {
        let count = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if count == 0 || count >= buffer.len() {
            return Err(Error::scope(None, "failed to verify canonical file path"));
        }
        let actual = &buffer[..count];
        let expected_wide: Vec<u16> = expected.as_os_str().encode_wide().collect();
        if !same_wide(&expected_wide, actual) {
            return Err(Error::Denied);
        }
        Ok(())
    })
}

pub(super) fn info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut result = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut result) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

pub(super) fn identity(file: &File) -> io::Result<Identity> {
    let mut result = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut result as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Identity(
        result.VolumeSerialNumber,
        result.FileId.Identifier,
    ))
}

impl Identity {
    pub(super) fn bytes(self) -> [u8; 24] {
        let mut bytes = [0; 24];
        bytes[..8].copy_from_slice(&self.0.to_le_bytes());
        bytes[8..].copy_from_slice(&self.1);
        bytes
    }
}

pub(super) fn read(mut file: &File, limit: usize) -> Result<Vec<u8>> {
    optimal_core::perf::READS.add(1);
    let mut bytes = Vec::new();
    (&mut file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(Error::ReadFileLimit { limit });
    }
    Ok(bytes)
}

pub(super) fn read_sized(file: &File, size: u64, limit: usize) -> Result<Vec<u8>> {
    if size > limit as u64 {
        return Err(Error::ReadFileLimit { limit });
    }
    let mut bytes = Vec::new();
    if !read_exact_into(file, size as usize, limit, &mut bytes)? {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    Ok(bytes)
}

pub(super) fn read_exact_into(
    mut file: &File,
    size: usize,
    limit: usize,
    bytes: &mut Vec<u8>,
) -> Result<bool> {
    if size > limit {
        return Err(Error::ReadFileLimit { limit });
    }
    optimal_core::perf::READS.add(1);
    bytes.clear();
    if size == 0 {
        return Ok(true);
    }
    bytes.resize(size, 0);
    let mut offset = 0;
    while offset < size {
        match file.read(&mut bytes[offset..]) {
            Ok(0) => {
                bytes.truncate(offset);
                return Ok(false);
            }
            Ok(n) => offset += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(true)
}

pub(super) fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_name_accepts_unicode_case_variants_and_rejects_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let lower = dir.path().join("café.txt");
        fs::write(&lower, b"ok").unwrap();
        let canonical = fs::canonicalize(&lower).unwrap();
        let upper = canonical.with_file_name("CAFÉ.TXT");
        let wrong = canonical.with_file_name("cafe.txt");
        let file = File::open(&lower).unwrap();
        check_name(&file, &canonical).unwrap();
        check_name(&file, &upper).unwrap();
        assert!(check_name(&file, &wrong).is_err());
    }
}
