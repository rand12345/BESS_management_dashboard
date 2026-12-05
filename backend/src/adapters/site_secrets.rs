//! Backend-owned Octopus credentials. Errors deliberately contain no file contents.
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Secrets {
    #[serde(default)]
    sites: BTreeMap<String, SiteSecret>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SiteSecret {
    octopus_api_key: String,
}

fn load(path: &Path) -> Result<Secrets, String> {
    match fs::read_to_string(path) {
        Ok(contents) => toml::from_str(&contents).map_err(|_| {
            tracing::error!("Octopus secret store is corrupt; resolution uses an empty store");
            "Octopus secret store is corrupt".into()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Secrets::default()),
        Err(_) => {
            tracing::error!("Octopus secret store cannot be read");
            Err("Cannot read Octopus secret store".into())
        }
    }
}

pub fn stored_key(path: Option<&Path>, site: &str) -> Option<String> {
    path.and_then(|p| load(p).ok())
        .and_then(|mut s| s.sites.remove(site))
        .map(|s| s.octopus_api_key)
}

/// Callers serialize edits. Refuse corrupt stores on writes, preserving other sites.
pub fn set_key(path: &Path, site: &str, key: Option<&str>) -> Result<(), String> {
    let mut secrets = load(path)?;
    match key {
        Some(key) => {
            secrets.sites.insert(
                site.into(),
                SiteSecret {
                    octopus_api_key: key.into(),
                },
            );
        }
        None => {
            if secrets.sites.remove(site).is_none() {
                return Ok(());
            }
        }
    }
    let contents = toml::to_string(&secrets).map_err(|_| "Cannot encode Octopus secret store")?;
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".site-secrets-{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // On Windows the containing directory ACL controls access.
        let mut file = options.open(&temp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        fs::File::open(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result.map_err(|_| "Cannot save Octopus secret store".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secret_store_is_atomic_private_site_scoped_and_corruption_safe() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("site-secrets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let path = root.join("site-secrets.toml");
        assert_eq!(stored_key(Some(&path), "a"), None);
        set_key(&path, "a", Some(concat!("sk_live_", "FAKE000000000006"))).unwrap();
        set_key(&path, "b", Some(concat!("sk_test_", "FAKE000000000007"))).unwrap();
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            stored_key(Some(&path), "a").as_deref(),
            Some(concat!("sk_live_", "FAKE000000000006"))
        );
        set_key(&path, "a", None).unwrap();
        assert_eq!(stored_key(Some(&path), "a"), None);
        assert_eq!(
            stored_key(Some(&path), "b").as_deref(),
            Some(concat!("sk_test_", "FAKE000000000007"))
        );
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            1,
            "no atomic-write temporary left behind"
        );
        fs::write(&path, "SECRET-CORRUPT-CONTENT = [").unwrap();
        let original = fs::read(&path).unwrap();
        assert_eq!(stored_key(Some(&path), "b"), None);
        let error = set_key(&path, "a", Some(concat!("sk_live_", "FAKE000000000008"))).unwrap_err();
        assert!(!error.contains("SECRET-CORRUPT-CONTENT"));
        assert!(!error.contains(concat!("sk_live_", "FAKE000000000008")));
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
#[test]
fn documents_secret_sidecar_fields() {
    use super::toml_config::configuration_docs::assert_struct;
    assert_struct::<Secrets>("");
    assert_struct::<SiteSecret>("sites.<id>");
}
