use super::{Error, Result};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, LocalFree},
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, GetAce, GetSidIdentifierAuthority, GetSidSubAuthority,
        GetSidSubAuthorityCount, IsValidSid,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileIdInfo, GetDriveTypeW, GetFileInformationByHandle,
        GetFileInformationByHandleEx, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
        READ_CONTROL,
    },
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
        WindowsProgramming::DRIVE_FIXED,
    },
};

pub(super) const MAX_FILE: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Relative(String);

impl Relative {
    pub(super) fn parse(value: &str) -> Result<Self> {
        if value == "." {
            return Ok(Self(String::new()));
        }
        let value = value.replace('\\', "/");
        if value.len() > 512
            || value.split('/').count() > 32
            || !value.split('/').all(safe_component)
        {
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
        if self.0.is_empty() {
            Self::parse(name)
        } else {
            Self::parse(&format!("{}/{name}", self.0))
        }
    }

    pub(super) fn join(&self, root: &Path) -> PathBuf {
        let mut path = root.to_owned();
        path.extend(self.parts());
        path
    }
}

fn safe_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with(['.', ' '])
        || part
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return false;
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit()
                || matches!(suffix, "¹" | "²" | "³")
        })
}

pub(super) fn same_name(left: &str, right: &str) -> bool {
    let left: Vec<_> = left.encode_utf16().collect();
    let right: Vec<_> = right.encode_utf16().collect();
    // Explicit lengths let Windows compare ordinal names without locale rules.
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

pub(super) fn is_prefix(prefix: &Relative, path: &Relative) -> bool {
    prefix.parts().count() <= path.parts().count()
        && prefix
            .parts()
            .zip(path.parts())
            .all(|(left, right)| same_name(left, right))
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct Identity(u64, [u8; 16]);

pub(super) struct Root {
    path: PathBuf,
    pub(super) identity: Identity,
    // Retain each ancestor so the resolved path cannot be redirected by a rename.
    _ancestors: Vec<File>,
}

impl Root {
    pub(super) fn display_name(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
    #[cfg(feature = "persistence")]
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
        let path = fs::canonicalize(path)?;
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return Err(Error::ScopeUnavailable);
        };
        if !matches!(prefix.kind(), Prefix::VerbatimDisk(_))
            || components.next() != Some(Component::RootDir)
        {
            return Err(Error::ScopeUnavailable);
        }
        let mut location = PathBuf::from(prefix.as_os_str());
        location.push("\\");
        if unsafe { GetDriveTypeW(wide(&location).as_ptr()) } != DRIVE_FIXED {
            return Err(Error::ScopeUnavailable);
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
            return Err(Error::ScopeUnavailable);
        }
        Ok(Self {
            path,
            identity: identity(root)?,
            _ancestors: ancestors,
        })
    }

    pub(super) fn root_handle(&self) -> &File {
        self._ancestors.last().expect("root handle")
    }

    pub(super) fn directory(&self, path: &Relative) -> Result<Directory> {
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
        })
    }

    pub(super) fn target(&self, path: &Relative) -> Result<(Directory, PathBuf)> {
        let mut parts = path.parts();
        let name = parts.next_back().ok_or(Error::Denied)?;
        let parent = self.pin_dirs(parts)?;
        let target = parent.path.join(name);
        Ok((parent, target))
    }

    pub(super) fn file(&self, path: &Relative) -> Result<(Directory, File)> {
        let (parent, target) = self.target(path)?;
        Ok((parent, open_file(&target)?))
    }
}

pub(super) struct Directory {
    pub(super) path: PathBuf,
    _guards: Vec<File>,
}

pub(super) fn open_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let info = info(&file)?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0
        || info.nNumberOfLinks != 1
    {
        return Err(Error::Denied);
    }
    check_name(&file, path)?;
    Ok(file)
}

pub(super) fn open_directory(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .access_mode(GENERIC_READ | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let attributes = info(&file)?.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || attributes & FILE_ATTRIBUTE_DIRECTORY == 0
    {
        return Err(Error::Denied);
    }
    check_name(&file, path)?;
    Ok(file)
}

fn check_name(file: &File, expected: &Path) -> Result<()> {
    let mut buffer = [0; 32768];
    let count = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } as usize;
    // Compare the full normalized spelling. This rejects DOS short-name aliases.
    if count == 0 || count >= buffer.len() {
        return Err(Error::ScopeUnavailable);
    }
    let actual = std::ffi::OsString::from_wide(&buffer[..count]);
    if !expected.as_os_str().eq_ignore_ascii_case(&actual) {
        return Err(Error::Denied);
    }
    Ok(())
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
    let mut bytes = Vec::new();
    (&mut file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(Error::ReadFileLimit { limit });
    }
    Ok(bytes)
}

pub(super) fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

/// A copied view cannot enforce exclusions if the source explicitly grants access
/// to app packages. Inspect ACLs without opening excluded file contents.
pub(super) fn audit_acl(file: &File) -> Result<()> {
    let mut descriptor = null_mut();
    let mut acl: *mut ACL = null_mut();
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        )
    };
    struct Descriptor(windows_sys::Win32::Security::PSECURITY_DESCRIPTOR);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0.cast());
                }
            }
        }
    }
    let _descriptor = Descriptor(descriptor);
    if status != 0 || acl.is_null() {
        return Err(Error::ScopeUnavailable);
    }
    for index in 0..u32::from(unsafe { (*acl).AceCount }) {
        let mut entry = null_mut();
        if unsafe { GetAce(acl, index, &mut entry) } == 0 {
            return Err(Error::ScopeUnavailable);
        }
        match u32::from(unsafe { (*entry.cast::<ACE_HEADER>()).AceType }) {
            ACCESS_DENIED_ACE_TYPE => (),
            ACCESS_ALLOWED_ACE_TYPE => {
                let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
                let sid = unsafe { (&raw mut (*ace).SidStart).cast() };
                if unsafe { IsValidSid(sid) } == 0 {
                    return Err(Error::ScopeUnavailable);
                }
                let authority = unsafe { (*GetSidIdentifierAuthority(sid)).Value };
                let restricted_code = authority == [0, 0, 0, 0, 0, 5]
                    && unsafe {
                        *GetSidSubAuthorityCount(sid) == 1 && *GetSidSubAuthority(sid, 0) == 12
                    };
                if authority == [0, 0, 0, 0, 0, 15] || restricted_code {
                    return Err(Error::ScopeUnavailable);
                }
            }
            _ => return Err(Error::ScopeUnavailable),
        }
    }
    Ok(())
}

pub(super) fn audit_leaf(path: &Path) -> Result<()> {
    // The caller supplies a native directory entry from a pinned parent.
    // User-supplied paths go through open_file, which also rejects DOS aliases.
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    if info(&file)?.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Error::ScopeUnavailable);
    }
    audit_acl(&file)
}
