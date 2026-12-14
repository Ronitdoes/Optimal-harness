//! Launch the sibling service without inheriting desktop handles.

use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOW,
        WaitForSingleObject,
    },
};

pub struct ManagedProcess(OwnedHandle);

impl ManagedProcess {
    pub fn spawn(executable: &Path, arguments: &[OsString]) -> io::Result<Self> {
        let mut command = optimal_workspace::argv_command_line(executable, arguments)?;
        let program: Vec<u16> = executable.as_os_str().encode_wide().chain([0]).collect();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        // The service outlives the launching window. Inherited handles could
        // keep the caller's output pipe open until the service exits.
        let created = unsafe {
            CreateProcessW(
                program.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_NO_WINDOW,
                null(),
                null(),
                &startup,
                &mut process,
            )
        };
        if created == 0 {
            return Err(io::Error::last_os_error());
        }
        drop(unsafe { OwnedHandle::from_raw_handle(process.hThread) });
        Ok(Self(unsafe {
            OwnedHandle::from_raw_handle(process.hProcess)
        }))
    }

    pub fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        let process = self.0.as_raw_handle();
        match unsafe { WaitForSingleObject(process, 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(process, &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(ExitStatus::from_raw(code)))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}
