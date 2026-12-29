use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use iroh::SecretKey;

const SERVICE: &str = "com.octoberware.iridium";
const ACCOUNT: &str = "identity";
const FALLBACK_FILE: &str = "identity.key";

/// Used to distinguish from where the identity was loaded
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    /// Operating system keychain
    Keychain,
    /// Identity file
    File,
}

/// The identity saved on this device, or create a new one that is then saved for next time
///
/// # Errors
///
/// If a saved identity file is unreadable or a new one cannot be written
pub fn load_or_create(data_dir: &Path, keychain: bool) -> Result<(SecretKey, Location)> {
    let file = data_dir.join(FALLBACK_FILE);

    if file.exists() {
        return Ok((read_file(&file)?, Location::File));
    }

    if keychain {
        match keychain_load() {
            Ok(Some(secret)) => return Ok((secret, Location::Keychain)),
            Ok(None) => {
                let secret = SecretKey::generate();
                match keychain_save(&secret) {
                    Ok(()) => return Ok((secret, Location::Keychain)),
                    Err(e) => tracing::warn!("could not save identity to the keychain: {e:#}"),
                }
                write_file(&file, &secret)?;
                return Ok((secret, Location::File));
            }
            Err(e) => tracing::warn!("keychain unavailable: {e:#}"),
        }
    }

    let secret = SecretKey::generate();
    write_file(&file, &secret)?;
    Ok((secret, Location::File))
}

fn keychain_load() -> Result<Option<SecretKey>> {
    let entry = keyring::Entry::new(SERVICE, ACCOUNT)?;
    match entry.get_secret() {
        Ok(bytes) => Ok(Some(parse(&bytes)?)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn keychain_save(secret: &SecretKey) -> Result<()> {
    let entry = keyring::Entry::new(SERVICE, ACCOUNT)?;
    entry.set_secret(&secret.to_bytes())?;

    match keychain_load()? {
        Some(saved) if saved.to_bytes() == secret.to_bytes() => Ok(()),
        _ => bail!("the keychain did not return the identity that was just saved"),
    }
}

fn parse(bytes: &[u8]) -> Result<SecretKey> {
    let bytes: [u8; 32] = bytes
        .try_into()
        .ok()
        .context("saved identity has the wrong length")?;
    Ok(SecretKey::from_bytes(&bytes))
}

fn read_file(path: &Path) -> Result<SecretKey> {
    let bytes =
        std::fs::read(path).with_context(|| format!("reading identity {}", path.display()))?;
    parse(&bytes)
}

fn write_file(path: &Path, secret: &SecretKey) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("creating identity {}", path.display()))?;
    file.write_all(&secret.to_bytes())?;
    file.sync_all()?;
    tracing::warn!(
        "identity saved to {} because no OS credential store is available",
        path.display()
    );
    Ok(())
}
