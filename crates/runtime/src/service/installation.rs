//! Keep the installed executables out of setup while they are running.

use std::{
    ffi::OsStr,
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::Path,
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND,
    System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE},
};

// Keep these names in sync with packaging/optimal.iss.
const APP_MUTEX: &str = r"Local\Optimal.InstalledApp.B4A38F42";
const SETUP_MUTEX: &str = r"Local\Optimal.Installer.B4A38F42";

pub fn protect_running_app() -> io::Result<Option<OwnedHandle>> {
    if !in_release_directory(&std::env::current_exe()?) {
        return Ok(None);
    }
    let name: Vec<u16> = APP_MUTEX.encode_utf16().chain([0]).collect();
    let guard = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if guard.is_null() {
        return Err(io::Error::last_os_error());
    }
    let guard = unsafe { OwnedHandle::from_raw_handle(guard) };

    // Publish our presence before checking setup. Setup creates its marker
    // before checking for running processes, so the two cannot pass each other.
    let name: Vec<u16> = SETUP_MUTEX.encode_utf16().chain([0]).collect();
    let setup = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if !setup.is_null() {
        drop(unsafe { OwnedHandle::from_raw_handle(setup) });
        return Err(io::Error::other(
            "Optimal Setup is running. Close it before starting Optimal.",
        ));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_FILE_NOT_FOUND as i32) {
        return Err(error);
    }
    Ok(Some(guard))
}

fn in_release_directory(executable: &Path) -> bool {
    // Setup puts each desktop build under {app}\releases\<release>.
    executable
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case(OsStr::new("releases")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setup_marker_is_scoped_to_installed_releases() {
        assert!(in_release_directory(Path::new(
            r"C:\Install\Optimal\releases\0.1.0-pair\optimal-desktop.exe"
        )));
        assert!(!in_release_directory(Path::new(
            r"D:\source\target\debug\optimal-desktop.exe"
        )));
        assert!(!in_release_directory(Path::new(
            r"D:\source\target\release\optimal-desktop.exe"
        )));
    }
}
