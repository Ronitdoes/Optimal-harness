use super::platform::Apartment;
use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            Variant::{VT_BOOL, VT_BSTR, VT_I4, VariantToInt32Array},
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{
                FindWindowExW, GW_ENABLEDPOPUP, GetForegroundWindow, GetLastActivePopup, GetWindow,
                GetWindowThreadProcessId, IsWindowVisible, OBJID_CLIENT,
            },
        },
    },
    core::{BSTR, Interface, w},
};

use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    },
};

struct DpiGuard(DPI_AWARENESS_CONTEXT);

impl Drop for DpiGuard {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

const MAX_CHILDREN: i32 = 64;
const MAX_RUNTIME_ID: usize = 32;
const TIMEOUT_MS: u32 = 500;
const MAX_PROPERTY_UTF16: usize = 32_768;

fn property_text(text: BSTR) -> Option<String> {
    if text.len() > MAX_PROPERTY_UTF16 {
        return None;
    }
    String::from_utf16(&text).ok()
}

#[derive(Clone, PartialEq, Eq)]
pub struct DirectControls {
    pub title: String,
    pub bounds: [i32; 4],
    pub children: Vec<Control>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Control {
    pub runtime_id: Vec<i32>,
    pub role: &'static str,
    pub label: String,
    pub automation_id: String,
    pub frame: [i32; 4],
    pub enabled: bool,
    pub focused: bool,
    pub value: Option<String>,
    pub selected: Option<bool>,
}

fn frame(element: &IUIAutomationElement) -> Option<[i32; 4]> {
    let r = unsafe { element.CachedBoundingRectangle().ok()? };
    let w = r.right.checked_sub(r.left)?;
    let h = r.bottom.checked_sub(r.top)?;
    (w > 0 && h > 0).then_some([r.left, r.top, w, h])
}

fn window_bounds(hwnd: HWND) -> Option<[i32; 4]> {
    let mut r = RECT::default();
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd.0,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    };
    (result == 0).then_some([
        r.left,
        r.top,
        r.right.checked_sub(r.left)?,
        r.bottom.checked_sub(r.top)?,
    ])
}

fn control(element: IUIAutomationElement, pid: u32) -> Option<Control> {
    unsafe {
        if element.CachedProcessId().ok()? as u32 != pid
            || element.CachedIsPassword().ok()?.as_bool()
        {
            return None;
        }
        let role = match element.CachedControlType().ok()? {
            id if id == UIA_EditControlTypeId => "Edit",
            id if id == UIA_CheckBoxControlTypeId => "CheckBox",
            id if id == UIA_ButtonControlTypeId => "Button",
            id if id == UIA_PaneControlTypeId => "Pane",
            id if id == UIA_ListControlTypeId => "List",
            id if id == UIA_TextControlTypeId => "Text",
            id if id == UIA_TitleBarControlTypeId => "TitleBar",
            _ => return None,
        };
        let property = |id| element.GetCachedPropertyValueEx(id, true).ok();
        let mut id = [0; MAX_RUNTIME_ID];
        let mut size = 0;
        VariantToInt32Array(&property(UIA_RuntimeIdPropertyId)?, &mut id, &mut size).ok()?;
        if size == 0 {
            return None;
        }
        let value = if role == "Edit" {
            let readonly = property(UIA_ValueIsReadOnlyPropertyId)?;
            let password = property(UIA_IsPasswordPropertyId)?;
            let text = property(UIA_ValueValuePropertyId)?;
            if readonly.Anonymous.Anonymous.vt != VT_BOOL
                || bool::try_from(&readonly).ok()?
                || password.Anonymous.Anonymous.vt != VT_BOOL
                || bool::try_from(&password).ok()?
                || text.Anonymous.Anonymous.vt != VT_BSTR
            {
                return None;
            }
            Some(property_text(BSTR::try_from(&text).ok()?)?)
        } else {
            None
        };
        let selected = if role == "CheckBox" {
            let toggle = property(UIA_ToggleToggleStatePropertyId)?;
            if toggle.Anonymous.Anonymous.vt != VT_I4 {
                return None;
            }
            Some(match i32::try_from(&toggle).ok()? {
                0 => false,
                1 => true,
                _ => return None,
            })
        } else {
            None
        };
        Some(Control {
            runtime_id: id.get(..size as usize)?.to_vec(),
            role,
            label: property_text(element.CachedName().ok()?)?,
            automation_id: property_text(element.CachedAutomationId().ok()?)?,
            frame: frame(&element)?,
            enabled: element.CachedIsEnabled().ok()?.as_bool(),
            focused: element.CachedHasKeyboardFocus().ok()?.as_bool(),
            value,
            selected,
        })
    }
}

pub enum RendererState {
    Pending,
    Ready,
}

pub fn request_renderer_accessibility(pid: u32, window_id: u64) -> Option<RendererState> {
    let root = HWND(window_id as _);
    if root.0.is_null() || pid == 0 {
        return None;
    }
    unsafe {
        let mut owner = 0;
        if GetWindowThreadProcessId(root, Some(&mut owner)) == 0
            || owner != pid
            || !IsWindowVisible(root).as_bool()
        {
            return None;
        }
        let mut previous = None;
        for _ in 0..MAX_CHILDREN {
            let Ok(child) = FindWindowExW(
                Some(root),
                previous,
                w!("Chrome_RenderWidgetHostHWND"),
                None,
            ) else {
                break;
            };
            previous = Some(child);
            if !IsWindowVisible(child).as_bool()
                || GetWindowThreadProcessId(child, Some(&mut owner)) == 0
                || owner != pid
            {
                continue;
            }
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            let _apartment = Apartment;
            let mut ptr = std::ptr::null_mut();
            AccessibleObjectFromWindow(child, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut ptr)
                .ok()?;
            if ptr.is_null() {
                return None;
            }
            let accessible = IAccessible::from_raw(ptr);
            return Some(if accessible.accChildCount().is_ok_and(|n| n > 0) {
                RendererState::Ready
            } else {
                RendererState::Pending
            });
        }
    }
    None
}

pub fn direct_controls(pid: u32, window_id: u64) -> Option<DirectControls> {
    let hwnd = HWND(window_id as _);
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _apartment = Apartment;
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if previous.is_null() {
            return None;
        }
        let _dpi = DpiGuard(previous);
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        automation.SetConnectionTimeout(TIMEOUT_MS).ok()?;
        automation.SetTransactionTimeout(TIMEOUT_MS).ok()?;
        let cache = automation.CreateCacheRequest().ok()?;
        cache
            .SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0))
            .ok()?;
        cache
            .SetTreeFilter(&automation.ControlViewCondition().ok()?)
            .ok()?;
        cache
            .SetAutomationElementMode(AutomationElementMode_None)
            .ok()?;
        for id in [
            UIA_ProcessIdPropertyId,
            UIA_NativeWindowHandlePropertyId,
            UIA_RuntimeIdPropertyId,
            UIA_NamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_ValueValuePropertyId,
            UIA_ValueIsReadOnlyPropertyId,
            UIA_ToggleToggleStatePropertyId,
        ] {
            cache.AddProperty(id).ok()?;
        }
        let root = automation.ElementFromHandleBuildCache(hwnd, &cache).ok()?;
        if root.CachedNativeWindowHandle().ok()? != hwnd
            || root.CachedProcessId().ok()? as u32 != pid
            || root.CachedControlType().ok()? != UIA_WindowControlTypeId
            || !root.CachedIsEnabled().ok()?.as_bool()
            || root.CachedIsPassword().ok()?.as_bool()
            || GetLastActivePopup(hwnd) != hwnd
            || GetWindow(hwnd, GW_ENABLEDPOPUP).is_ok_and(|popup| popup != hwnd)
        {
            return None;
        }
        let nodes = root.GetCachedChildren().ok()?;
        let count = nodes.Length().ok()?;
        if !(1..=MAX_CHILDREN).contains(&count) {
            return None;
        }
        let mut children = Vec::new();
        for i in 0..count {
            let child = control(nodes.GetElement(i).ok()?, pid)?;
            if children
                .iter()
                .any(|c: &Control| c.runtime_id == child.runtime_id)
            {
                return None;
            }
            children.push(child);
        }
        if GetForegroundWindow() == hwnd
            && !root.CachedHasKeyboardFocus().ok()?.as_bool()
            && !children.iter().any(|c| c.focused)
        {
            return None;
        }
        Some(DirectControls {
            title: property_text(root.CachedName().ok()?)?,
            bounds: window_bounds(hwnd)?,
            children,
        })
    }
}
