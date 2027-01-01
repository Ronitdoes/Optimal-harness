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

pub fn address_bar(pid: u32, window_id: u64) -> Option<Control> {
    with_address(pid, window_id, |value, _| value)
}

fn with_window<T>(
    pid: u32,
    window_id: u64,
    apply: impl FnOnce(&IUIAutomation2, &IUIAutomationElement) -> Option<T>,
) -> Option<T> {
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
        let root = automation.ElementFromHandle(hwnd).ok()?;
        if root.CurrentProcessId().ok()? as u32 != pid
            || root.CurrentNativeWindowHandle().ok()? != hwnd
            || root.CurrentControlType().ok()? != UIA_WindowControlTypeId
            || !root.CurrentIsEnabled().ok()?.as_bool()
            || GetLastActivePopup(hwnd) != hwnd
            || GetWindow(hwnd, GW_ENABLEDPOPUP).is_ok_and(|popup| popup != hwnd)
        {
            return None;
        }
        apply(&automation, &root)
    }
}

#[derive(Debug)]
pub enum LinkError {
    Unavailable(super::Availability),
    Cancelled,
    Unknown,
}

pub fn invoke_link(
    pid: u32,
    window_id: u64,
    label: &str,
    url: &str,
    frame: [i32; 4],
    authorized: impl Fn() -> bool,
) -> Result<(), LinkError> {
    with_window(pid, window_id, |automation, root| unsafe {
        let condition = automation
            .CreatePropertyCondition(UIA_NamePropertyId, &BSTR::from(label).into())
            .ok()?;
        let matches = root.FindAll(TreeScope_Descendants, &condition).ok()?;
        let count = matches.Length().ok()?;
        if !(1..=MAX_CHILDREN).contains(&count) {
            return None;
        }
        let mut found = None;
        for i in 0..count {
            let node = matches.GetElement(i).ok()?;
            if node.CurrentControlType().ok()? != UIA_HyperlinkControlTypeId {
                continue;
            }
            let r = node.CurrentBoundingRectangle().ok()?;
            if [
                r.left,
                r.top,
                r.right.checked_sub(r.left)?,
                r.bottom.checked_sub(r.top)?,
            ] == frame
            {
                if found.is_some() {
                    return None;
                }
                found = Some(node);
            }
        }
        let link = found?;
        let walker = automation.ControlViewWalker().ok()?;
        let mut node = link.clone();
        let mut document = false;
        for _ in 0..MAX_CHILDREN {
            if node.CurrentProcessId().ok()? as u32 != pid {
                return None;
            }
            if automation.CompareElements(&node, root).ok()?.as_bool() {
                if !document
                    || !link.CurrentIsEnabled().ok()?.as_bool()
                    || link.CurrentIsPassword().ok()?.as_bool()
                    || property_text(link.CurrentName().ok()?)? != label
                    || property_text(
                        BSTR::try_from(
                            &link
                                .GetCurrentPropertyValue(UIA_ValueValuePropertyId)
                                .ok()?,
                        )
                        .ok()?,
                    )? != url
                {
                    return None;
                }
                let pattern = link
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .ok()?;
                let status = super::availability(Some((pid, window_id)), true);
                if status != super::Availability::Ready {
                    return Some(Err(LinkError::Unavailable(status)));
                }
                if !authorized() {
                    return Some(Err(LinkError::Cancelled));
                }
                return Some(pattern.Invoke().map_err(|_| LinkError::Unknown));
            }
            let role = node.CurrentControlType().ok()?;
            if role == UIA_WindowControlTypeId {
                return None;
            }
            document |= role == UIA_DocumentControlTypeId;
            node = walker.GetParentElement(&node).ok()?;
        }
        None
    })
    .ok_or(LinkError::Unavailable(super::Availability::Changed))?
}

fn with_address<T>(
    pid: u32,
    window_id: u64,
    apply: impl FnOnce(Control, &IUIAutomationElement) -> T,
) -> Option<T> {
    with_window(pid, window_id, |automation, root| unsafe {
        let condition = automation
            .CreatePropertyCondition(UIA_AutomationIdPropertyId, &BSTR::from("view_1012").into())
            .ok()?;
        let cache = automation.CreateCacheRequest().ok()?;
        cache.SetTreeScope(TreeScope_Element).ok()?;
        for id in [
            UIA_ProcessIdPropertyId,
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
        ] {
            cache.AddProperty(id).ok()?;
        }
        let edit = root
            .FindFirstBuildCache(TreeScope_Descendants, &condition, &cache)
            .ok()?;
        let value = control(edit.clone(), pid)?;
        let walker = automation.ControlViewWalker().ok()?;
        let mut node = edit.clone();
        let mut toolbar = false;
        for _ in 0..16 {
            node = walker.GetParentElement(&node).ok()?;
            if node.CurrentProcessId().ok()? as u32 != pid {
                return None;
            }
            let role = node.CurrentControlType().ok()?;
            if role == UIA_DocumentControlTypeId {
                return None;
            }
            toolbar |= role == UIA_ToolBarControlTypeId;
            if automation.CompareElements(&node, root).ok()?.as_bool() {
                if !toolbar || value.role != "Edit" || !value.enabled {
                    return None;
                }
                return Some(apply(value, &edit));
            }
        }
        None
    })
}

#[derive(Debug)]
pub enum AddressError {
    Unavailable(super::Availability),
    Inactive,
    FocusPending,
    Cancelled,
    Unknown,
}

pub fn focus_address(
    pid: u32,
    window_id: u64,
    expected: &Control,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<[i32; 4], AddressError> {
    let changed = AddressError::Unavailable(super::Availability::Changed);
    let bounds = window_bounds(HWND(window_id as _)).ok_or(changed)?;
    with_address(pid, window_id, |value, edit| {
        if &value != expected {
            return Err(AddressError::Unavailable(super::Availability::Changed));
        }
        for target in [None, Some((pid, window_id))] {
            let status = super::availability(target, true);
            if status != super::Availability::Ready {
                return Err(AddressError::Unavailable(status));
            }
        }
        if cancel.is_cancelled() {
            return Err(AddressError::Cancelled);
        }
        if !value.focused {
            unsafe { edit.SetFocus() }.map_err(|_| AddressError::Inactive)?;
        }
        Ok(bounds)
    })
    .ok_or(AddressError::FocusPending)?
}

fn same_focused_edit(expected: &Control, current: &Control) -> bool {
    let mut focused = expected.clone();
    focused.focused = true;
    if !expected.focused {
        let [x, y, w, h] = expected.frame.map(i64::from);
        let [left, top, width, height] = current.frame.map(i64::from);
        if !(left..left + width).contains(&(x + w / 2))
            || !(top..top + height).contains(&(y + h / 2))
        {
            return false;
        }
        focused.frame = current.frame;
    }
    &focused == current
}

fn confirm_address_focus(
    expected: &Control,
    mut read: impl FnMut() -> Option<Control>,
) -> Result<(), AddressError> {
    let current = read().ok_or(AddressError::FocusPending)?;
    if !expected.focused && &current == expected {
        return Err(AddressError::FocusPending);
    }
    if !same_focused_edit(expected, &current) {
        return Err(AddressError::Unavailable(super::Availability::Changed));
    }
    if current.frame != expected.frame {
        let again = read().ok_or(AddressError::FocusPending)?;
        if !same_focused_edit(expected, &again) {
            return Err(AddressError::Unavailable(super::Availability::Changed));
        }
        if again != current {
            return Err(AddressError::FocusPending);
        }
    }
    Ok(())
}

pub fn submit_address(
    pid: u32,
    window_id: u64,
    expected: &Control,
    focus_bounds: Option<[i32; 4]>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(), AddressError> {
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_KEYDOWN},
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RETURN, VK_RWIN, VK_SHIFT,
    };
    let hwnd = HWND(window_id as _);
    if expected.focused == focus_bounds.is_some() {
        return Err(AddressError::Unavailable(super::Availability::Changed));
    }
    confirm_address_focus(expected, || address_bar(pid, window_id))?;
    if focus_bounds.is_some_and(|bounds| window_bounds(hwnd) != Some(bounds)) {
        return Err(AddressError::Unavailable(super::Availability::Changed));
    }
    if cancel.is_cancelled() {
        return Err(AddressError::Cancelled);
    }
    let status = super::availability(Some((pid, window_id)), true);
    if status != super::Availability::Ready {
        return Err(AddressError::Unavailable(status));
    }
    if unsafe { GetForegroundWindow() } != hwnd {
        return Err(AddressError::Inactive);
    }
    if [VK_MENU, VK_SHIFT, VK_CONTROL, VK_RETURN, VK_LWIN, VK_RWIN]
        .iter()
        .any(|k| unsafe { GetAsyncKeyState(i32::from(*k)) } < 0)
    {
        return Err(AddressError::Unavailable(super::Availability::Busy));
    }
    if cancel.is_cancelled() {
        return Err(AddressError::Cancelled);
    }
    let result = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_KEYDOWN,
            WPARAM(usize::from(VK_RETURN)),
            LPARAM(0x001c0001),
            SMTO_BLOCK | SMTO_ABORTIFHUNG,
            TIMEOUT_MS,
            None,
        )
    };
    if result.0 == 0 {
        return Err(AddressError::Unknown);
    }
    Ok(())
}

#[test]
fn toolbar_focus_can_resize_the_same_edit_but_never_retarget_input() {
    let old = Control {
        runtime_id: vec![1],
        role: "Edit",
        label: "Address".into(),
        automation_id: "view_1012".into(),
        frame: [40, 20, 400, 25],
        enabled: true,
        focused: false,
        value: Some("https://example.org/".into()),
        selected: None,
    };
    let mut focused = old.clone();
    focused.focused = true;
    focused.frame = [32, 20, 416, 25];
    assert!(same_focused_edit(&old, &focused));
    assert!(confirm_address_focus(&old, || Some(focused.clone())).is_ok());
    let mut resize = focused.clone();
    resize.frame[2] += 1;
    for second in [None, Some(resize)] {
        let mut frames = [Some(focused.clone()), second].into_iter();
        assert!(matches!(
            confirm_address_focus(&old, || frames.next().unwrap()),
            Err(AddressError::FocusPending)
        ));
    }
    let mut changed = focused.clone();
    changed.value = Some("https://example.org/other".into());
    assert!(!same_focused_edit(&old, &changed));
    let mut frames = [focused.clone(), changed.clone()].into_iter();
    assert!(matches!(
        confirm_address_focus(&old, || frames.next()),
        Err(AddressError::Unavailable(super::Availability::Changed))
    ));
    changed = focused.clone();
    changed.runtime_id = vec![2];
    assert!(!same_focused_edit(&old, &changed));
    changed = focused.clone();
    changed.frame[1] += 50;
    assert!(!same_focused_edit(&old, &changed));
    changed = focused.clone();
    changed.frame[0] += 1;
    assert!(!same_focused_edit(&focused, &changed));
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
