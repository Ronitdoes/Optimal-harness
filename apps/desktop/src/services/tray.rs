//! Subclass the existing GPUI window so closing it can leave work in the tray.
use super::connection::Connection;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    UI::{Shell::*, WindowsAndMessaging::*},
};
const TRAY: u32 = WM_APP + 185;
const CHECK: usize = 0x4f7074;

struct Tray {
    connection: Connection,
    runtime: tokio::runtime::Handle,
    hidden: bool,
    notified: bool,
    pending: Arc<AtomicBool>,
    polling: Arc<AtomicBool>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn icon(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
        uCallbackMessage: TRAY,
        hIcon: unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) },
        ..Default::default()
    };
    data.szTip[..8].copy_from_slice(&wide("Optimal"));
    data
}

pub fn install(window: &gpui_kit::Window, connection: Connection, runtime: tokio::runtime::Handle) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return;
    };
    let hwnd = raw.hwnd.get() as HWND;
    let state = Box::into_raw(Box::new(Tray {
        connection,
        runtime,
        hidden: false,
        notified: false,
        pending: Arc::default(),
        polling: Arc::default(),
    }));
    // The subclass owns this allocation until WM_NCDESTROY on the UI thread.
    unsafe {
        if SetWindowSubclass(hwnd, Some(callback), CHECK, state as usize) == 0 {
            drop(Box::from_raw(state));
        }
    }
}

unsafe extern "system" fn callback(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    ptr: usize,
) -> LRESULT {
    unsafe {
        let state = ptr as *mut Tray;
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(callback), id);
            KillTimer(hwnd, CHECK);
            if (*state).hidden {
                Shell_NotifyIconW(NIM_DELETE, &icon(hwnd));
            }
            drop(Box::from_raw(state));
            return DefSubclassProc(hwnd, msg, w, l);
        }
        if msg == WM_CLOSE || (msg == WM_TIMER && w == CHECK) {
            let tray = &mut *state;
            let host = &tray.connection.0;
            let (busy, approval) = host.service.desktop_activity();
            if msg == WM_CLOSE && !tray.hidden {
                if SetTimer(hwnd, CHECK, 750, None) == 0 {
                    return 0;
                }
                if Shell_NotifyIconW(NIM_ADD, &icon(hwnd)) == 0 {
                    KillTimer(hwnd, CHECK);
                    return 0;
                }
                tray.hidden = true;
                tray.pending.store(true, Ordering::Release);
                ShowWindow(hwnd, SW_HIDE);
            }
            if tray.hidden {
                let pending = tray.pending.load(Ordering::Acquire);
                if !busy
                    && !pending
                    && !host.automation.busy()
                    && !tray.polling.load(Ordering::Acquire)
                {
                    KillTimer(hwnd, CHECK);
                    return DefSubclassProc(hwnd, WM_CLOSE, 0, 0);
                }
                if (approval || (pending && msg == WM_TIMER)) && !tray.notified {
                    let mut data = icon(hwnd);
                    data.uFlags = NIF_INFO;
                    let info = wide("Open Optimal to review a pending approval.");
                    data.szInfo[..info.len()].copy_from_slice(&info);
                    data.szInfoTitle[..8].copy_from_slice(&wide("Optimal"));
                    Shell_NotifyIconW(NIM_MODIFY, &data);
                    tray.notified = true;
                } else if !approval && !pending {
                    tray.notified = false;
                }
                if !tray.polling.swap(true, Ordering::AcqRel) {
                    let pending = tray.pending.clone();
                    let polling = tray.polling.clone();
                    let db = host.database.clone();
                    tray.runtime.spawn(async move {
                        pending.store(
                            db.pending().await.is_ok_and(|p| !p.is_empty()),
                            Ordering::Release,
                        );
                        polling.store(false, Ordering::Release);
                    });
                }
            }
            return 0;
        }
        if msg == TRAY {
            let choice = match l as u32 {
                WM_LBUTTONUP | NIN_BALLOONUSERCLICK => 1,
                WM_RBUTTONUP => {
                    let menu = CreatePopupMenu();
                    AppendMenuW(menu, MF_STRING, 1, wide("Open Optimal").as_ptr());
                    AppendMenuW(
                        menu,
                        MF_STRING,
                        2,
                        wide("Stop all background commands").as_ptr(),
                    );
                    AppendMenuW(menu, MF_STRING, 3, wide("Disable automation API").as_ptr());
                    let mut point = POINT::default();
                    GetCursorPos(&mut point);
                    SetForegroundWindow(hwnd);
                    let result = TrackPopupMenu(
                        menu,
                        TPM_RETURNCMD | TPM_RIGHTBUTTON,
                        point.x,
                        point.y,
                        0,
                        hwnd,
                        std::ptr::null(),
                    );
                    DestroyMenu(menu);
                    result
                }
                _ => 0,
            };
            match choice {
                1 => {
                    (*state).hidden = false;
                    (*state).notified = false;
                    KillTimer(hwnd, CHECK);
                    Shell_NotifyIconW(NIM_DELETE, &icon(hwnd));
                    ShowWindow(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                }
                2 => {
                    let tray = &*state;
                    let service = tray.connection.0.service.clone();
                    tray.runtime
                        .spawn_blocking(move || service.stop_background());
                }
                3 => {
                    let tray = &*state;
                    tray.connection.0.automation.disable();
                }
                _ => {}
            }
            return 0;
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}
