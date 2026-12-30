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
const LABEL: *const u16 = w!("Optimal has control");
const HOTKEY: i32 = 1;
const KEY_COLOR: u32 = 0xff00ff;
const ACCENT: u32 = 0xf0df55;
const BACKGROUND: u32 = 0x231e19;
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

fn icon_rect() -> RECT {
    RECT {
        left: px(10),
        top: px(4),
        right: px(42),
        bottom: px(36),
    }
}

unsafe fn draw_cursor(dc: HDC, elapsed: Duration) {
    let (dx, dy, ripple) = badge_cursor(elapsed);
    let scale = px(32) as f32 / 32.;
    let point = |x: f32, y: f32| POINT {
        x: px(10) + (x * scale).round() as i32,
        y: px(4) + (y * scale).round() as i32,
    };
    unsafe {
        SetDCBrushColor(dc, BACKGROUND);
        FillRect(dc, &icon_rect(), GetStockObject(DC_BRUSH));
        if ripple > 0. && ripple < 1. {
            let radius = 8. * ripple;
            let a = point(12. - radius, 9. - radius);
            let b = point(12. + radius, 9. + radius);
            let fade =
                |start: u32, end: u32| (start as f32 + (end - start) as f32 * (1. - ripple)) as u32;
            SetDCPenColor(dc, fade(25, 85) | fade(30, 223) << 8 | fade(35, 240) << 16);
            Ellipse(dc, a.x, a.y, b.x, b.y);
        }
        let points = [
            (0., 0.),
            (3., 15.),
            (6., 11.),
            (10., 17.),
            (13., 15.),
            (9., 9.),
            (15., 8.),
        ]
        .map(|(x, y)| point(8. + dx + x, 12. + dy + y));
        SetDCBrushColor(dc, ACCENT);
        SetDCPenColor(dc, ACCENT);
        Polygon(dc, points.as_ptr(), points.len() as i32);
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
        let badge = rect.right > rect.bottom;
        let icon = icon_rect();
        let icon_only = badge
            && paint.rcPaint.left >= icon.left
            && paint.rcPaint.right <= icon.right
            && paint.rcPaint.top >= icon.top
            && paint.rcPaint.bottom <= icon.bottom;
        if !icon_only {
            SetDCBrushColor(dc, KEY_COLOR);
            FillRect(dc, &rect, brush);
        }
        if badge && !icon_only {
            SetDCPenColor(dc, 0x504941);
            SetDCBrushColor(dc, BACKGROUND);
            RoundRect(dc, 0, 0, rect.right, rect.bottom, rect.bottom, rect.bottom);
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
            rect.left = px(46);
            DrawTextW(dc, LABEL, -1, &mut rect, DT_SINGLELINE | DT_VCENTER);
            SelectObject(dc, previous);
            DeleteObject(font);
        }
        if badge {
            draw_cursor(
                dc,
                Duration::from_millis(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u64),
            );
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
    let x = (unsafe { GetSystemMetrics(SM_CXSCREEN) } - px(BADGE_WIDTH)) / 2;
    let Some(badge) = Overlay::create(LABEL, x, px(14), BADGE_WIDTH, BADGE_HEIGHT) else {
        return;
    };
    let mut pointer: Option<Overlay> = None;
    let started = Instant::now();
    let icon = icon_rect();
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
                        let target = *control.cursor.borrow_and_update();
                        if let Some((x, y)) =
                            target.filter(|_| !control.native_cursor).and_then(anchor)
                        {
                            if let Some(pointer) = &pointer {
                                SetWindowPos(
                                    pointer.0,
                                    HWND_TOPMOST,
                                    x,
                                    y,
                                    0,
                                    0,
                                    SWP_NOSIZE | SWP_NOACTIVATE,
                                );
                            } else {
                                pointer = Overlay::create(w!("Optimal cursor"), x, y, 30, 32);
                            }
                        } else {
                            pointer = None;
                        }
                    }
                    Ok(false) => {}
                }
                let elapsed = if crate::app::motion::reduced_motion() {
                    0
                } else {
                    (started.elapsed().as_millis() % CURSOR_PERIOD_MS) as isize
                };
                if SetWindowLongPtrW(badge.0, GWLP_USERDATA, elapsed) != elapsed {
                    InvalidateRect(badge.0, &icon, 0);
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
