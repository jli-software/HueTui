//! Where settings and the bridge key live.
//!
//! The key goes to the system keychain. The config file holds nothing secret.

use std::fmt;
use std::fs;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// A bridge key that cannot end up in logs by accident.
#[derive(Clone)]
pub struct Key(String);

impl Key {
    pub fn new(text: &str) -> Result<Self> {
        let text = text.trim();
        if !(10..=128).contains(&text.len()) || !text.bytes().all(|b| b.is_ascii_graphic()) {
            bail!("this does not look like a Hue key");
        }
        Ok(Self(text.to_owned()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(hidden)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyStore {
    Keychain,
    File,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub bridge_id: String,
    pub address: IpAddr,
    pub key_store: KeyStore,
}

const SERVICE: &str = "huetui";

fn dir() -> Result<PathBuf> {
    let base = dirs::config_dir().context("no config folder found for this user")?;
    Ok(base.join("huetui"))
}

fn config_path() -> Result<PathBuf> {
    Ok(dir()?.join("config.json"))
}

fn key_path() -> Result<PathBuf> {
    Ok(dir()?.join("key"))
}

/// Write a file only its owner can read, replacing the old one in one step.
fn write_private(path: &Path, content: &[u8]) -> Result<()> {
    let folder = path.parent().context("path has no folder")?;
    fs::create_dir_all(folder)?;
    let temp = path.with_extension("tmp");
    let _ = fs::remove_file(&temp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    file.write_all(content)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path).with_context(|| format!("cannot write {}", path.display()))
}

impl Config {
    pub fn load() -> Result<Option<Self>> {
        let path = config_path()?;
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .with_context(|| format!("{} is damaged, run: huetui pair", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        write_private(&config_path()?, &serde_json::to_vec_pretty(self)?)
    }

    pub fn key(&self) -> Result<Key> {
        let text = match self.key_store {
            KeyStore::Keychain => keyring::Entry::new(SERVICE, &self.bridge_id)
                .and_then(|entry| entry.get_password())
                .context("cannot read the key from the system keychain (new key: huetui pair)")?,
            KeyStore::File => {
                let path = key_path()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&path)
                        .context("the key file is missing, run: huetui pair")?
                        .permissions()
                        .mode();
                    if mode & 0o077 != 0 {
                        bail!(
                            "{} is readable by others, fix it with: chmod 600",
                            path.display()
                        );
                    }
                }
                fs::read_to_string(path).context("the key file is missing, run: huetui pair")?
            }
        };
        Key::new(&text)
    }

    /// Remove key and settings from this device.
    pub fn forget(self) -> Result<()> {
        match self.key_store {
            KeyStore::Keychain => {
                let entry = keyring::Entry::new(SERVICE, &self.bridge_id)?;
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => {}
                    Err(e) => return Err(e).context("cannot remove the key from the keychain"),
                }
            }
            KeyStore::File => remove_if_there(&key_path()?)?,
        }
        remove_if_there(&config_path()?)
    }
}

fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Store the key and prove it can be read back.
pub fn store_in_keychain(bridge_id: &str, key: &Key) -> Result<()> {
    let entry = keyring::Entry::new(SERVICE, bridge_id)?;
    entry.set_password(key.expose())?;
    if keyring::Entry::new(SERVICE, bridge_id)?.get_password()? != key.expose() {
        bail!("the keychain returned a different value");
    }
    Ok(())
}

pub fn store_in_file(key: &Key) -> Result<PathBuf> {
    let path = key_path()?;
    write_private(&path, key.expose().as_bytes())?;
    Ok(path)
}

/// Drop a key file left over from an earlier pairing.
pub fn remove_key_file() -> Result<()> {
    remove_if_there(&key_path()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_never_printed_and_is_checked() {
        let key = Key::new(" not-a-real-key-0000 \n").unwrap();
        assert_eq!(key.expose(), "not-a-real-key-0000");
        assert!(!format!("{key:?}").contains("real"));
        assert!(Key::new("with\r\nheader: injection").is_err());
        assert!(Key::new("").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("huetui-test-{}", std::process::id()));
        let path = dir.join("key");
        write_private(&path, b"one").unwrap();
        write_private(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }
}
