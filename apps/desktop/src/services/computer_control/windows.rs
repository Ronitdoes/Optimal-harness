use super::*;
use optimal_runtime::service::extensions::CursorTarget;
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForSystem, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};

const CLASS: *const u16 = w!("OptimalComputerControl");
const LABEL: *const u16 = w!("Optimal agent has control");
const HOTKEY: i32 = 1;
const KEY_COLOR: u32 = 0xff00ff;
const ACCENT: u32 = 0xf0df55;
const POLL_MS: u32 = 25;

fn px(value: i32) -> i32 {
    (value * unsafe { GetDpiForSystem() }.max(96) as i32 + 48) / 96
}

struct Overlay(HWND);

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

impl Overlay {
    fn create(text: *const u16, x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        unsafe {
            let handle = CreateWindowExW(
                WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                CLASS,
                text,
                WS_POPUP,
                x,
                y,
                px(width),
                px(height),
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if handle.is_null() {
                return None;
            }
            let window = Self(handle);
            if SetLayeredWindowAttributes(handle, KEY_COLOR, 255, LWA_COLORKEY) == 0 {
                return None;
            }
            SetWindowDisplayAffinity(handle, WDA_EXCLUDEFROMCAPTURE);
            ShowWindow(handle, SW_SHOWNOACTIVATE);
            UpdateWindow(handle);
            Some(window)
        }
    }
}

unsafe extern "system" fn paint(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg != WM_PAINT {
            return DefWindowProcW(hwnd, msg, w, l);
        }
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let brush = GetStockObject(DC_BRUSH);
        let old = SelectObject(dc, brush);
        let pen = SelectObject(dc, GetStockObject(DC_PEN));
        SetDCBrushColor(dc, KEY_COLOR);
        FillRect(dc, &rect, brush);
        if rect.right > rect.bottom {
            SetDCPenColor(dc, 0x555044);
            SetDCBrushColor(dc, 0x25211d);
            RoundRect(dc, 0, 0, rect.right, rect.bottom, px(40), px(40));
            SetDCBrushColor(dc, ACCENT);
            SetDCPenColor(dc, ACCENT);
            Ellipse(dc, px(17), px(17), px(27), px(27));
            let font = CreateFontW(
                -px(14),
                0,
                0,
                0,
                FW_SEMIBOLD as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                ANTIALIASED_QUALITY as u32,
                0,
                w!("Segoe UI"),
            );
            let previous = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0xffffff);
            rect.left = px(37);
            DrawTextW(dc, LABEL, -1, &mut rect, DT_SINGLELINE | DT_VCENTER);
            SetTextColor(dc, ACCENT);
            rect.right -= px(18);
            DrawTextW(
                dc,
                w!("Esc ×3 to take back"),
                -1,
                &mut rect,
                DT_SINGLELINE | DT_VCENTER | DT_RIGHT,
            );
            SelectObject(dc, previous);
            DeleteObject(font);
        } else {
            let points = [
                (1, 1),
                (6, 27),
                (12, 20),
                (18, 30),
                (23, 27),
                (17, 17),
                (27, 16),
            ]
            .map(|(x, y)| POINT { x: px(x), y: px(y) });
            SetDCBrushColor(dc, ACCENT);
            SetDCPenColor(dc, 0x201c15);
            Polygon(dc, points.as_ptr(), points.len() as i32);
        }
        SelectObject(dc, old);
        SelectObject(dc, pen);
        EndPaint(hwnd, &paint);
        0
    }
}

fn anchor(target: CursorTarget) -> Option<(i32, i32)> {
    struct Search {
        target: CursorTarget,
        found: HWND,
    }
    unsafe extern "system" fn matching(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe {
            let search = &mut *(data as *mut Search);
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == search.target.pid
                && IsWindowVisible(hwnd) != 0
                && IsIconic(hwnd) == 0
                && search.target.window.is_none_or(|id| id == hwnd as u64)
            {
                search.found = hwnd;
                return 0;
            }
            1
        }
    }
    unsafe {
        let mut search = Search {
            target,
            found: null_mut(),
        };
        EnumWindows(Some(matching), (&mut search as *mut Search) as LPARAM);
        let mut bounds = RECT::default();
        if search.found.is_null() || GetWindowRect(search.found, &mut bounds) == 0 {
            return None;
        }
        let (x, y) = target.position.unwrap_or_else(|| {
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let thread = GetWindowThreadProcessId(search.found, null_mut());
            if GetGUIThreadInfo(thread, &mut info) != 0 && !info.hwndCaret.is_null() {
                let mut point = POINT {
                    x: info.rcCaret.left,
                    y: info.rcCaret.bottom,
                };
                if ClientToScreen(info.hwndCaret, &mut point) != 0 {
                    return (point.x - bounds.left, point.y - bounds.top);
                }
            }
            (px(20), px(42))
        });
        let x = bounds.left.checked_add(x)?;
        let y = bounds.top.checked_add(y)?;
        (x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom)
            .then_some((x, y))
    }
}

pub(super) fn show(mut control: ComputerControl) {
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*REGISTERED.get_or_init(|| unsafe {
        RegisterClassW(&WNDCLASSW {
            hInstance: GetModuleHandleW(null()),
            lpfnWndProc: Some(paint),
            lpszClassName: CLASS,
            ..Default::default()
        }) != 0
    }) {
        return;
    }
    let x = (unsafe { GetSystemMetrics(SM_CXSCREEN) } - px(366)) / 2;
    let default = (x - px(31), px(24));
    let Some(badge) = Overlay::create(LABEL, x, px(14), 366, 44) else {
        return;
    };
    let Some(pointer) = Overlay::create(w!("Optimal cursor"), default.0, default.1, 30, 32) else {
        return;
    };
    unsafe {
        if RegisterHotKey(badge.0, HOTKEY, MOD_NOREPEAT, VK_ESCAPE as u32) == 0 {
            return;
        }
        if control.ready.send(()).is_ok() {
            let mut keys = StopKeys::default();
            let mut msg = MSG::default();
            while !control.stop.is_cancelled() {
                match control.cursor.has_changed() {
                    Err(_) => break,
                    Ok(true) => {
                        if control.native_cursor {
                            control.cursor.borrow_and_update();
                            ShowWindow(pointer.0, SW_HIDE);
                            continue;
                        }
                        let (x, y) = control
                            .cursor
                            .borrow_and_update()
                            .and_then(anchor)
                            .unwrap_or(default);
                        SetWindowPos(
                            pointer.0,
                            HWND_TOPMOST,
                            x,
                            y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                    Ok(false) => {}
                }
                MsgWaitForMultipleObjectsEx(0, null(), POLL_MS, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_HOTKEY
                        && msg.hwnd == badge.0
                        && msg.wParam == HOTKEY as usize
                    {
                        if keys.press(Instant::now()) {
                            control.stop.cancel();
                            break;
                        }
                    } else if msg.message == WM_QUIT || msg.message == WM_CLOSE {
                        control.stop.cancel();
                        break;
                    } else {
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
        UnregisterHotKey(badge.0, HOTKEY);
    }
}
