//! Checks a real Nextcloud or OpenCloud server for what the sync relies on.
//!
//! ```sh
//! cargo run -p sc-app --example cloud_probe -- nextcloud https://cloud.example.org
//! cargo run -p sc-app --example cloud_probe -- opencloud https://cloud.example.org
//! ```
//!
//! Opens the browser for the login, works in a new folder
//! `ssh-connect-probe-<pid>` and removes that folder and the login again.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use oc_api::{NextcloudProvider, OpenCloudProvider};
use oc_auth::KeyringStore;
use oc_storage::{RemoteStorage, StorageError, StorageProvider, WriteCondition};

const KEYRING_SERVICE: &str = "ssh-connect-probe";

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(kind), Some(url)) = (args.next(), args.next()) else {
        return Err("usage: cloud_probe <nextcloud|opencloud> <server-url>".into());
    };
    let store = KeyringStore::with_service(KEYRING_SERVICE);
    let provider: Box<dyn StorageProvider> = match kind.as_str() {
        "nextcloud" => Box::new(NextcloudProvider::new(&url, store, "probe")?),
        "opencloud" => Box::new(OpenCloudProvider::new(&url, store, "probe")?),
        other => return Err(format!("unknown provider '{other}'").into()),
    };

    println!("Login im Browser bestätigen ...");
    provider.login(true, Duration::from_secs(300)).await?;
    let result = probe(provider.as_ref()).await;
    provider.logout().await?;
    println!("ok    Logout");
    result
}

async fn probe(provider: &dyn StorageProvider) -> Result<(), Box<dyn Error>> {
    let roots = provider.roots().await?;
    for root in &roots {
        println!("ok    Root '{}' ({})", root.name, root.kind);
    }
    let root = roots
        .iter()
        .find(|root| root.kind == "personal")
        .or(roots.first())
        .ok_or("no storage root")?;
    let storage = provider.storage(&root.id)?;
    let folder = format!("ssh-connect-probe-{}", std::process::id());
    let result = exercise(storage.as_ref(), &folder).await;
    storage.delete(&folder).await?;
    println!("ok    Testordner entfernt");
    result
}

async fn exercise(storage: &dyn RemoteStorage, folder: &str) -> Result<(), Box<dyn Error>> {
    let devices = format!("{folder}/devices");
    let path = format!("{devices}/probe.vault");
    if storage.stat(folder).await?.is_some() {
        return Err("probe folder already exists".into());
    }
    storage.create_dir(folder).await?;
    storage.create_dir(&devices).await?;
    println!("ok    Ordner angelegt");

    let first = put(storage, &path, b"one", Some(WriteCondition::CreateNew)).await?;
    println!("ok    Upload, ETag aus Antwort: {}", first.is_some());
    report_rejected(
        "CreateNew auf vorhandene Datei",
        put(storage, &path, b"xxx", Some(WriteCondition::CreateNew)).await,
    )?;

    let listed = list_etag(storage, &devices).await?;
    println!("ok    ETag in Auflistung: {}", listed.is_some());
    println!("info  ETag Upload == Auflistung: {}", first == listed);

    // Nextcloud derives the ETag from the time in seconds and the size.
    put(storage, &path, b"111", None).await?;
    let same_second = list_etag(storage, &devices).await? == listed;
    println!("info  ETag bleibt bei schnellem Überschreiben gleich: {same_second}");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    put(storage, &path, b"two", None).await?;
    let changed = list_etag(storage, &devices).await?;
    if changed == listed {
        return Err("ETag did not change after an update".into());
    }
    println!("ok    ETag ändert sich beim Überschreiben");
    if let Some(etag) = listed {
        report_rejected(
            "IfMatch mit altem ETag",
            put(
                storage,
                &path,
                b"xxx",
                Some(WriteCondition::IfMatch { etag }),
            )
            .await,
        )?;
    }

    let mut download = storage.download(&path, None, None).await?;
    let mut content = Vec::new();
    while let Some(chunk) = download.chunk().await? {
        content.extend_from_slice(&chunk);
    }
    if content != b"two" {
        return Err("downloaded content differs".into());
    }
    println!("ok    Download stimmt überein");
    Ok(())
}

async fn put(
    storage: &dyn RemoteStorage,
    path: &str,
    content: &[u8],
    condition: Option<WriteCondition>,
) -> Result<Option<String>, StorageError> {
    let file = tempfile::NamedTempFile::new()
        .and_then(|file| std::fs::write(file.path(), content).map(|()| file))
        .map_err(|error| StorageError::protocol(error.to_string()))?;
    storage
        .upload(
            path,
            file.path(),
            content.len() as u64,
            condition,
            Arc::new(|_| {}),
        )
        .await
}

async fn list_etag(
    storage: &dyn RemoteStorage,
    folder: &str,
) -> Result<Option<String>, Box<dyn Error>> {
    let listing = storage.list(folder).await?;
    let entry = listing
        .children
        .into_iter()
        .find(|entry| entry.name == "probe.vault")
        .ok_or("uploaded file is missing in the listing")?;
    Ok(entry.etag)
}

fn report_rejected(
    what: &str,
    result: Result<Option<String>, StorageError>,
) -> Result<(), StorageError> {
    match result {
        Err(StorageError::PreconditionFailed) => println!("ok    {what}: abgelehnt"),
        Ok(_) => println!("WARN  {what}: vom Server angenommen"),
        Err(error) => return Err(error),
    }
    Ok(())
}
