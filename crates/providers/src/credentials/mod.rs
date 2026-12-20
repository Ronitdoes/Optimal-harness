//! One provider namespace across native user credential stores.

#[cfg(windows)]
use std::{io, ptr::null_mut};
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredEnumerateW, CredFree, CredReadW, CredWriteW,
    },
};
#[cfg(windows)]
use zeroize::Zeroize;
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::{clear, load, store};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::{clear, load, store};

#[cfg(windows)]
pub const STORE_NAME: &str = "Windows Credential Manager";
#[cfg(target_os = "macos")]
pub const STORE_NAME: &str = "macOS Keychain";
#[cfg(target_os = "linux")]
pub const STORE_NAME: &str = "Secret Service";

const TARGET: &str = "Optimal/OpenRouter";

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("invalid provider ID or API key")]
    Invalid,
    #[error(
        "{STORE_NAME} is unavailable. Unlock the credential store or configure an environment key."
    )]
    Unavailable,
}

pub fn load_openrouter() -> Result<Option<Zeroizing<String>>, CredentialError> {
    load(TARGET)
}

pub fn store_openrouter(key: &str) -> Result<(), CredentialError> {
    store(TARGET, key)
}

pub fn clear_openrouter() -> Result<(), CredentialError> {
    clear(TARGET)
}

fn provider_target(id: &str) -> Result<String, CredentialError> {
    if id.is_empty()
        || id.len() > 128
        || !id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        return Err(CredentialError::Invalid);
    }
    Ok(if id == "openrouter" {
        TARGET.into()
    } else {
        format!("Optimal/Providers/{id}")
    })
}

pub fn load_provider(id: &str) -> Result<Option<Zeroizing<String>>, CredentialError> {
    load(&provider_target(id)?)
}

pub fn store_provider(id: &str, key: &str) -> Result<(), CredentialError> {
    store(&provider_target(id)?, key)
}

pub fn clear_provider(id: &str) -> Result<(), CredentialError> {
    clear(&provider_target(id)?)
}

/// Returns provider IDs with saved credentials without reading secret blobs.
#[cfg(windows)]
pub fn list_saved_providers() -> Vec<String> {
    let filter = target("Optimal/*");
    let mut count = 0u32;
    let mut raw: *mut *mut CREDENTIALW = null_mut();
    if unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut raw) } == 0 {
        return Vec::new();
    }
    struct Owned(*mut *mut CREDENTIALW);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                CredFree(self.0.cast());
            }
        }
    }
    let _owned = Owned(raw);
    if raw.is_null() || count == 0 {
        return Vec::new();
    }
    let entries = unsafe { std::slice::from_raw_parts(raw, count as usize) };
    let mut ids = Vec::new();
    for &entry in entries {
        let Some(cred) = (unsafe { entry.as_ref() }) else {
            continue;
        };
        if cred.Type != CRED_TYPE_GENERIC || cred.TargetName.is_null() {
            continue;
        }
        let mut len = 0usize;
        unsafe {
            while *cred.TargetName.add(len) != 0 {
                len += 1;
            }
        }
        let wide = unsafe { std::slice::from_raw_parts(cred.TargetName, len) };
        let Ok(name) = String::from_utf16(wide) else {
            continue;
        };
        if name == TARGET {
            ids.push("openrouter".to_owned());
        } else if let Some(id) = name.strip_prefix("Optimal/Providers/")
            && !id.is_empty()
        {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

#[cfg(not(windows))]
pub fn list_saved_providers() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
fn target(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

fn valid(bytes: &[u8]) -> bool {
    #[cfg(windows)]
    const LIMIT: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;
    #[cfg(unix)]
    const LIMIT: usize = 2560;
    !bytes.is_empty() && bytes.len() <= LIMIT && bytes.iter().all(u8::is_ascii_graphic)
}

#[cfg(unix)]
fn decode(bytes: &[u8]) -> Result<Zeroizing<String>, CredentialError> {
    if !valid(bytes) {
        return Err(CredentialError::Invalid);
    }
    Ok(Zeroizing::new(
        std::str::from_utf8(bytes)
            .map_err(|_| CredentialError::Invalid)?
            .to_owned(),
    ))
}

#[cfg(windows)]
fn missing() -> bool {
    io::Error::last_os_error().raw_os_error() == Some(ERROR_NOT_FOUND as i32)
}

#[cfg(windows)]
fn load(name: &str) -> Result<Option<Zeroizing<String>>, CredentialError> {
    let name = target(name);
    let mut raw = null_mut();
    if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
        return if missing() {
            Ok(None)
        } else {
            Err(CredentialError::Unavailable)
        };
    }
    struct Owned(*mut CREDENTIALW);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                CredFree(self.0.cast());
            }
        }
    }
    let raw = Owned(raw);
    let credential = unsafe { raw.0.as_ref() }.ok_or(CredentialError::Unavailable)?;
    if credential.CredentialBlob.is_null()
        || credential.CredentialBlobSize == 0
        || credential.CredentialBlobSize > CRED_MAX_CREDENTIAL_BLOB_SIZE
    {
        return Err(CredentialError::Invalid);
    }
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            credential.CredentialBlob,
            credential.CredentialBlobSize as usize,
        )
    };
    if !valid(bytes) {
        return Err(CredentialError::Invalid);
    }
    let key = std::str::from_utf8(bytes).map_err(|_| CredentialError::Invalid)?;
    let key = Zeroizing::new(key.to_owned());
    bytes.zeroize();
    Ok(Some(key))
}

#[cfg(windows)]
fn store(name: &str, key: &str) -> Result<(), CredentialError> {
    if !valid(key.as_bytes()) {
        return Err(CredentialError::Invalid);
    }
    let mut name = target(name);
    let mut secret = Zeroizing::new(key.as_bytes().to_vec());
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        CredentialBlobSize: secret.len() as u32,
        CredentialBlob: secret.as_mut_ptr(),
        ..Default::default()
    };
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(CredentialError::Unavailable);
    }
    Ok(())
}

#[cfg(windows)]
fn clear(name: &str) -> Result<(), CredentialError> {
    let name = target(name);
    if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 && !missing() {
        return Err(CredentialError::Unavailable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_names_and_secrets_are_rejected_before_store_access() {
        for id in ["", "unsafe/path", "a\nb"] {
            assert!(matches!(load_provider(id), Err(CredentialError::Invalid)));
        }
        for key in ["", " ", "abc\n", &"x".repeat(2561)] {
            assert!(matches!(
                store_provider("openrouter", key),
                Err(CredentialError::Invalid)
            ));
        }
    }

    #[test]
    #[cfg_attr(unix, ignore = "requires an unlocked native credential store")]
    fn native_credential_round_trip_and_delete() {
        let directory = tempfile::tempdir().unwrap();
        let suffix = directory.path().file_name().unwrap().to_string_lossy();
        let name = format!("Optimal/Test/OpenRouter/{}-{suffix}", std::process::id());
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = clear(&self.0);
            }
        }
        let test = Cleanup(name);
        assert!(load(&test.0).unwrap().is_none());
        assert!(matches!(
            store(&test.0, " \n"),
            Err(CredentialError::Invalid)
        ));
        store(&test.0, "phase3-dummy-key").unwrap();
        let saved = load(&test.0).unwrap().unwrap();
        assert!(*saved == "phase3-dummy-key");
        store(&test.0, "replacement-dummy-key").unwrap();
        assert_eq!(
            load(&test.0).unwrap().unwrap().as_str(),
            "replacement-dummy-key"
        );
        clear(&test.0).unwrap();
        clear(&test.0).unwrap();
        assert!(load(&test.0).unwrap().is_none());
    }
}
