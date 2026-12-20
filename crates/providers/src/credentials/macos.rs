use super::{CredentialError, Zeroizing, decode, valid};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use security_framework_sys::base::errSecItemNotFound;

const SERVICE: &str = "Optimal";

pub(super) fn load(name: &str) -> Result<Option<Zeroizing<String>>, CredentialError> {
    match get_generic_password(SERVICE, name) {
        Ok(bytes) => decode(&Zeroizing::new(bytes)).map(Some),
        Err(error) if error.code() == errSecItemNotFound => Ok(None),
        Err(_) => Err(CredentialError::Unavailable),
    }
}

pub(super) fn store(name: &str, key: &str) -> Result<(), CredentialError> {
    if !valid(key.as_bytes()) {
        return Err(CredentialError::Invalid);
    }
    set_generic_password(SERVICE, name, key.as_bytes()).map_err(|_| CredentialError::Unavailable)
}

pub(super) fn clear(name: &str) -> Result<(), CredentialError> {
    match delete_generic_password(SERVICE, name) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == errSecItemNotFound => Ok(()),
        Err(_) => Err(CredentialError::Unavailable),
    }
}
