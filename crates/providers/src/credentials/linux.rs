use super::{CredentialError, Zeroizing, decode, valid};
use futures_lite::future::block_on;
use oo7::dbus::{Collection, Service};
use std::collections::HashMap;

impl From<oo7::dbus::Error> for CredentialError {
    fn from(_: oo7::dbus::Error) -> Self {
        Self::Unavailable
    }
}

async fn collection() -> Result<Collection, CredentialError> {
    // Use D-Bus directly. Never create a file-backed keyring or unlock one on startup.
    let collection = Service::encrypted()
        .await?
        .with_alias(Service::DEFAULT_COLLECTION)
        .await?
        .ok_or(CredentialError::Unavailable)?;
    if collection.is_locked().await? {
        return Err(CredentialError::Unavailable);
    }
    Ok(collection)
}

fn attributes(name: &str) -> HashMap<&str, &str> {
    HashMap::from([("application", "Optimal"), ("account", name)])
}

pub(super) fn load(name: &str) -> Result<Option<Zeroizing<String>>, CredentialError> {
    block_on(async {
        let items = collection().await?.search_items(&attributes(name)).await?;
        match items.as_slice() {
            [] => Ok(None),
            [item] => decode(item.secret().await?.as_bytes()).map(Some),
            _ => Err(CredentialError::Invalid),
        }
    })
}

pub(super) fn store(name: &str, key: &str) -> Result<(), CredentialError> {
    if !valid(key.as_bytes()) {
        return Err(CredentialError::Invalid);
    }
    block_on(async {
        collection()
            .await?
            .create_item(name, &attributes(name), key, true, None)
            .await?;
        Ok(())
    })
}

pub(super) fn clear(name: &str) -> Result<(), CredentialError> {
    block_on(async {
        for item in collection().await?.search_items(&attributes(name)).await? {
            item.delete(None).await?;
        }
        Ok(())
    })
}
