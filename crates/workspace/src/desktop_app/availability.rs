#[derive(Debug, PartialEq, Eq)]
pub enum Availability {
    Ready,
    Busy,
    Locked,
    Changed,
}

const QUIET_MS: u32 = 450;

#[cfg(windows)]
pub fn availability(target: Option<(u32, u64)>, check_input: bool) -> Availability {
    use windows_sys::Win32::{
        System::{StationsAndDesktops::*, SystemInformation::GetTickCount},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return Availability::Locked;
        }
        let mut name = [0u16; 128];
        let mut bytes = 0;
        let read = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut bytes,
        );
        CloseDesktop(desktop);
        if read == 0
            || !String::from_utf16_lossy(&name)
                .trim_end_matches('\0')
                .eq_ignore_ascii_case("Default")
        {
            return Availability::Locked;
        }
        if let Some((pid, window)) = target {
            let hwnd = window as _;
            let mut owner = 0;
            if GetWindowThreadProcessId(hwnd, &mut owner) == 0
                || pid != owner
                || IsWindowVisible(hwnd) == 0
                || IsWindowEnabled(hwnd) == 0
            {
                return Availability::Changed;
            }
            if GetForegroundWindow() != hwnd {
                return Availability::Ready;
            }
        }
        let mut input = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if check_input
            && (GetLastInputInfo(&mut input) == 0
                || GetTickCount().wrapping_sub(input.dwTime) < QUIET_MS)
        {
            return Availability::Busy;
        }
    }
    Availability::Ready
}

#[cfg(target_os = "macos")]
pub fn availability(_: Option<(u32, u64)>, check_input: bool) -> Availability {
    type Object = *const std::ffi::c_void;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> Object;
        fn CGEventSourceSecondsSinceLastEventType(source: i32, event: u32) -> f64;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: Object,
            text: *const std::ffi::c_char,
            encoding: u32,
        ) -> Object;
        fn CFDictionaryGetValue(dict: Object, key: Object) -> Object;
        fn CFRelease(obj: Object);
        static kCFBooleanTrue: Object;
        static kCFBooleanFalse: Object;
    }
    unsafe {
        let session = CGSessionCopyCurrentDictionary();
        if session.is_null() {
            return Availability::Locked;
        }
        let flag = |s: &std::ffi::CStr| {
            let key = CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), 0x08000100);
            if key.is_null() {
                return std::ptr::null();
            }
            let value = CFDictionaryGetValue(session, key);
            CFRelease(key);
            value
        };
        let locked = flag(c"CGSSessionScreenIsLocked") == kCFBooleanTrue
            || flag(c"kCGSessionOnConsoleKey") == kCFBooleanFalse;
        CFRelease(session);
        if locked {
            return Availability::Locked;
        }
        if check_input
            && CGEventSourceSecondsSinceLastEventType(1, u32::MAX) * 1000.0 < f64::from(QUIET_MS)
        {
            return Availability::Busy;
        }
    }
    Availability::Ready
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn availability(_: Option<(u32, u64)>, check_input: bool) -> Availability {
    use std::{
        io::Read,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    fn probe(program: &str, args: &[&str]) -> Option<String> {
        let mut command = Command::new(program);
        command
            .env_clear()
            .current_dir("/")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in [
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
            "XDG_SESSION_ID",
            "DISPLAY",
            "XAUTHORITY",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command.spawn().ok()?;
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return None,
                Ok(None) if start.elapsed() < Duration::from_millis(250) => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        let mut text = String::new();
        child.stdout?.take(128).read_to_string(&mut text).ok()?;
        Some(text.trim().to_owned())
    }
    let lock = probe(
        "/usr/bin/loginctl",
        &["show-session", "self", "--property=LockedHint", "--value"],
    );
    if lock.as_deref() == Some("yes")
        || (lock.is_none()
            && probe(
                "/usr/bin/gdbus",
                &[
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.ScreenSaver",
                    "--object-path",
                    "/org/freedesktop/ScreenSaver",
                    "--method",
                    "org.freedesktop.ScreenSaver.GetActive",
                ],
            )
            .as_deref()
                == Some("(true,)"))
    {
        return Availability::Locked;
    }
    if check_input {
        let idle = probe("/usr/bin/xprintidle", &[]).or_else(|| {
            let status = probe(
                "/usr/bin/gdbus",
                &[
                    "call",
                    "--session",
                    "--dest",
                    "org.gnome.Mutter.IdleMonitor",
                    "--object-path",
                    "/org/gnome/Mutter/IdleMonitor/Core",
                    "--method",
                    "org.gnome.Mutter.IdleMonitor.GetIdletime",
                ],
            )?;
            Some(
                status
                    .strip_prefix("(uint64 ")?
                    .strip_suffix(",)")?
                    .to_owned(),
            )
        });
        if idle
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|ms| ms < QUIET_MS)
        {
            return Availability::Busy;
        }
    }
    Availability::Ready
}
