use super::*;
use windows::Win32::{
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    UI::{
        Shell::{
            BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
            SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
            SHGetIDListFromObject, SHGetKnownFolderItem, SIGDN_NORMALDISPLAY, ShellExecuteExW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn installed_app(
    name: &str,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<IShellItem, LaunchError> {
    let folder: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) }
            .map_err(|_| LaunchError::Unavailable)?;
    let entries: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems) }
        .map_err(|_| LaunchError::Unavailable)?;
    let wanted = name.to_lowercase();
    let mut selected = None;
    for _ in 0..MAX_ENTRIES {
        check(cancel, deadline)?;
        let mut next = [None];
        unsafe { entries.Next(&mut next, None) }.map_err(|_| LaunchError::Unavailable)?;
        let Some(item) = next[0].take() else {
            return selected.ok_or(LaunchError::NotFound);
        };
        let Ok(text) = (unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }) else {
            continue;
        };
        let label = unsafe { text.to_string() };
        unsafe { CoTaskMemFree(Some(text.0.cast())) };
        if label.is_ok_and(|label| label.to_lowercase() == wanted)
            && selected.replace(item).is_some()
        {
            return Err(LaunchError::Ambiguous);
        }
    }
    Err(LaunchError::Unavailable)
}

pub(super) fn open(
    name: &str,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<(), LaunchError> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .map_err(|_| LaunchError::Unavailable)?;
    let _apartment = Apartment;
    let app = installed_app(name, cancel, deadline)?;
    let id = unsafe { SHGetIDListFromObject(&app) }.map_err(|_| LaunchError::Unavailable)?;
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpIDList: id.cast(),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    let result = check(cancel, deadline)
        .and_then(|_| unsafe { ShellExecuteExW(&mut request) }.map_err(|_| LaunchError::Unknown));
    unsafe { CoTaskMemFree(Some(id.cast())) };
    result
}
