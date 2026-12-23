//! Owner-only AES-256-GCM fallback credential vault (`credentials.vault.toml` +
//! `credentials.key`) for headless environments without an OS keyring.

use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rand::TryRngCore as _;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

use crate::error::AuthError;

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const FORMAT_VERSION: u32 = 1;
const KEY_FILE_NAME: &str = "credentials.key";
const VAULT_FILE_NAME: &str = "credentials.vault.toml";

/// Local encrypted credential vault backed by `AES-256-GCM` (`aws-lc-rs`).
#[derive(Clone)]
pub(crate) struct Vault {
    dir: PathBuf,
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vault").field("dir", &self.dir).finish()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct VaultDocument {
    #[serde(default)]
    key: Vec<SealedRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SealedRecord {
    account: String,
    version: u32,
    nonce: String,
    sealed: String,
}

impl Vault {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub(crate) fn key_path(&self) -> PathBuf {
        self.dir.join(KEY_FILE_NAME)
    }

    pub(crate) fn vault_path(&self) -> PathBuf {
        self.dir.join(VAULT_FILE_NAME)
    }

    pub(crate) fn get(&self, account: &str) -> Result<Option<String>, AuthError> {
        let Some(bytes) = self.get_bytes(account)? else {
            return Ok(None);
        };
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| AuthError::VaultDamaged(format!("non-UTF-8 secret in `{account}`")))
    }

    pub(crate) fn get_bytes(&self, account: &str) -> Result<Option<Vec<u8>>, AuthError> {
        let vault_path = self.vault_path();
        if !vault_path.exists() {
            return Ok(None);
        }
        let doc = Self::read_document(&vault_path)?;
        let Some(record) = doc.key.iter().rev().find(|item| item.account == account) else {
            return Ok(None);
        };
        let Some(master_key) = self.read_existing_key()? else {
            return Err(AuthError::VaultKeyDamaged(format!(
                "missing `{KEY_FILE_NAME}` needed to decrypt `{account}`"
            )));
        };
        open_record_bytes(&master_key, record).map(Some)
    }

    pub(crate) fn set(&self, account: &str, secret: &str) -> Result<(), AuthError> {
        self.set_bytes(account, secret.as_bytes())
    }

    pub(crate) fn set_bytes(&self, account: &str, secret: &[u8]) -> Result<(), AuthError> {
        ensure_private_dir(&self.dir)?;
        let vault_path = self.vault_path();
        let mut doc = if vault_path.exists() {
            Self::read_document(&vault_path)?
        } else {
            VaultDocument::default()
        };
        let master_key = self.load_or_create_key()?;
        let sealed = seal_record_bytes(&master_key, account, secret)?;
        if let Some(existing) = doc.key.iter_mut().find(|item| item.account == account) {
            *existing = sealed;
        } else {
            doc.key.push(sealed);
        }
        self.write_document(&vault_path, &doc)
    }

    pub(crate) fn remove(&self, account: &str) -> Result<bool, AuthError> {
        let vault_path = self.vault_path();
        if !vault_path.exists() {
            return Ok(false);
        }
        let mut doc = Self::read_document(&vault_path)?;
        let before = doc.key.len();
        doc.key.retain(|item| item.account != account);
        if doc.key.len() == before {
            return Ok(false);
        }
        self.write_document(&vault_path, &doc)?;
        Ok(true)
    }

    fn read_document(path: &Path) -> Result<VaultDocument, AuthError> {
        let raw = fs::read_to_string(path)?;
        toml::from_str::<VaultDocument>(&raw)
            .map_err(|err| AuthError::VaultDamaged(format!("{}: {err}", path.display())))
    }

    fn write_document(&self, path: &Path, doc: &VaultDocument) -> Result<(), AuthError> {
        let mut body = String::from(
            "# Runvil encrypted credentials vault (AES-256-GCM).\n# Managed by `runvil auth`; editing sealed entries invalidates their authentication tag.\n",
        );
        for item in &doc.key {
            let _ = writeln!(body);
            let _ = writeln!(body, "[[key]]");
            let _ = writeln!(body, "account = {:?}", item.account);
            let _ = writeln!(body, "version = {}", item.version);
            let _ = writeln!(body, "nonce = {:?}", item.nonce);
            let _ = writeln!(body, "sealed = {:?}", item.sealed);
        }
        atomic_write_private(&self.dir, path, body.as_bytes())
    }

    fn read_existing_key(&self) -> Result<Option<[u8; KEY_LEN]>, AuthError> {
        let path = self.key_path();
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        parse_master_key(&raw, &path).map(Some)
    }

    fn load_or_create_key(&self) -> Result<[u8; KEY_LEN], AuthError> {
        if let Some(existing) = self.read_existing_key()? {
            return Ok(existing);
        }
        let path = self.key_path();
        let mut fresh = [0_u8; KEY_LEN];
        fill_random(&mut fresh)?;
        let mut encoded = hex_encode(&fresh);
        encoded.push('\n');

        let tmp = random_temp_path(&self.dir, KEY_FILE_NAME)?;
        write_new_private_file(&tmp, encoded.as_bytes())?;
        match fs::hard_link(&tmp, &path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                Ok(fresh)
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                let raw = fs::read_to_string(&path)?;
                parse_master_key(&raw, &path)
            }
            Err(_) => {
                // Filesystems that disallow hard links (such as certain network or FAT mounts):
                // re-check existence and rename only if still absent.
                if path.exists() {
                    let _ = fs::remove_file(&tmp);
                    let raw = fs::read_to_string(&path)?;
                    return parse_master_key(&raw, &path);
                }
                fs::rename(&tmp, &path)?;
                Ok(fresh)
            }
        }
    }
}

fn seal_record_bytes(
    master_key: &[u8; KEY_LEN],
    account: &str,
    secret: &[u8],
) -> Result<SealedRecord, AuthError> {
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    fill_random(&mut nonce_bytes)?;
    let unbound = UnboundKey::new(&AES_256_GCM, master_key)
        .map_err(|_| AuthError::Encrypt(String::from("invalid AES-256-GCM key length")))?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut in_out = secret.to_vec();
    key.seal_in_place_append_tag(nonce, Aad::from(account.as_bytes()), &mut in_out)
        .map_err(|_| AuthError::Encrypt(String::from("AES-256-GCM seal failed")))?;
    Ok(SealedRecord {
        account: account.to_owned(),
        version: FORMAT_VERSION,
        nonce: hex_encode(&nonce_bytes),
        sealed: hex_encode(&in_out),
    })
}

fn open_record_bytes(
    master_key: &[u8; KEY_LEN],
    record: &SealedRecord,
) -> Result<Vec<u8>, AuthError> {
    if record.version != FORMAT_VERSION {
        return Err(AuthError::VaultDamaged(format!(
            "unsupported vault version {} on `{}`",
            record.version, record.account
        )));
    }
    let nonce_vec = hex_decode(&record.nonce).ok_or_else(|| {
        AuthError::VaultDamaged(format!("malformed nonce hex on `{}`", record.account))
    })?;
    let nonce_bytes: [u8; NONCE_LEN] = nonce_vec.try_into().map_err(|_| {
        AuthError::VaultDamaged(format!("invalid nonce length on `{}`", record.account))
    })?;
    let mut ciphertext = hex_decode(&record.sealed).ok_or_else(|| {
        AuthError::VaultDamaged(format!("malformed ciphertext hex on `{}`", record.account))
    })?;
    let unbound = UnboundKey::new(&AES_256_GCM, master_key)
        .map_err(|_| AuthError::VaultDamaged(String::from("invalid AES-256-GCM key")))?;
    let key = LessSafeKey::new(unbound);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(record.account.as_bytes()),
            &mut ciphertext,
        )
        .map_err(|_| {
            AuthError::VaultDamaged(format!(
                "authentication tag mismatch on `{}` (entry tampered or key mismatched)",
                record.account
            ))
        })?;
    Ok(plaintext.to_vec())
}

fn parse_master_key(raw: &str, path: &Path) -> Result<[u8; KEY_LEN], AuthError> {
    let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.len() != KEY_LEN * 2
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(AuthError::VaultKeyDamaged(format!(
            "{} must hold 64 lowercase hex characters",
            path.display()
        )));
    }
    let decoded = hex_decode(trimmed)
        .ok_or_else(|| AuthError::VaultKeyDamaged(format!("invalid hex in {}", path.display())))?;
    decoded
        .try_into()
        .map_err(|_| AuthError::VaultKeyDamaged(format!("wrong key length in {}", path.display())))
}

pub(crate) fn fill_random(dest: &mut [u8]) -> Result<(), AuthError> {
    OsRng
        .try_fill_bytes(dest)
        .map_err(|err| AuthError::Random(err.to_string()))
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        let hi = nibble(bytes[idx])?;
        let lo = nibble(bytes[idx + 1])?;
        out.push((hi << 4) | lo);
        idx += 2;
    }
    Some(out)
}

const fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn ensure_private_dir(dir: &Path) -> Result<(), AuthError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

fn random_temp_path(dir: &Path, stem: &str) -> Result<PathBuf, AuthError> {
    let mut rand_suffix = [0_u8; 8];
    fill_random(&mut rand_suffix)?;
    Ok(dir.join(format!("{stem}.{}.rv-tmp", hex_encode(&rand_suffix))))
}

fn write_new_private_file(path: &Path, contents: &[u8]) -> Result<(), AuthError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

fn atomic_write_private(dir: &Path, target: &Path, contents: &[u8]) -> Result<(), AuthError> {
    let tmp = random_temp_path(dir, VAULT_FILE_NAME)?;
    let write_res = write_new_private_file(&tmp, contents);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(AuthError::Io(err));
    }
    #[cfg(unix)]
    if let Ok(folder) = fs::File::open(dir) {
        let _ = folder.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::Vault;
    use crate::error::AuthError;

    #[test]
    fn vault_round_trips_preserves_siblings_and_rejects_aad_swap_or_corrupt_key() {
        let dir = TempDir::new().expect("tempdir");
        let vault = Vault::new(dir.path().to_path_buf());

        assert_eq!(vault.get("GEMINI_API_KEY").expect("empty get"), None);
        vault
            .set("GEMINI_API_KEY", "AIzaSyTestSecretValue1234")
            .expect("set gemini");
        vault
            .set("BRAVE_API_KEY", "BSATestBraveKey987654")
            .expect("set brave");

        assert_eq!(
            vault.get("GEMINI_API_KEY").expect("get gemini").as_deref(),
            Some("AIzaSyTestSecretValue1234")
        );
        assert_eq!(
            vault.get("BRAVE_API_KEY").expect("get brave").as_deref(),
            Some("BSATestBraveKey987654")
        );

        let raw_vault = fs::read_to_string(vault.vault_path()).expect("read vault toml");
        assert!(!raw_vault.contains("AIzaSyTestSecretValue1234"));
        assert!(!raw_vault.contains("BSATestBraveKey987654"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let key_mode = fs::metadata(vault.key_path())
                .expect("key meta")
                .permissions()
                .mode();
            let vault_mode = fs::metadata(vault.vault_path())
                .expect("vault meta")
                .permissions()
                .mode();
            assert_eq!(key_mode & 0o077, 0);
            assert_eq!(vault_mode & 0o077, 0);
        }

        // Swapping an account label invalidates AAD authentication.
        let swapped = raw_vault.replace(
            "account = \"GEMINI_API_KEY\"",
            "account = \"OPENAI_API_KEY\"",
        );
        fs::write(vault.vault_path(), swapped).expect("write swapped");
        let aad_err = vault.get("OPENAI_API_KEY").expect_err("AAD swap must fail");
        assert!(matches!(aad_err, AuthError::VaultDamaged(_)));

        // Restore valid vault, remove one key, verify sibling survives.
        fs::write(vault.vault_path(), raw_vault).expect("restore vault");
        assert!(vault.remove("GEMINI_API_KEY").expect("remove gemini"));
        assert!(!vault.remove("GEMINI_API_KEY").expect("remove missing"));
        assert_eq!(vault.get("GEMINI_API_KEY").expect("deleted"), None);
        assert_eq!(
            vault
                .get("BRAVE_API_KEY")
                .expect("sibling intact")
                .as_deref(),
            Some("BSATestBraveKey987654")
        );

        // Damaged key file refuses writes instead of overwriting.
        fs::write(vault.key_path(), "NOT-VALID-HEX\n").expect("corrupt key");
        let write_err = vault
            .set("ANTHROPIC_API_KEY", "sk-ant-test")
            .expect_err("must refuse overwrite");
        assert!(matches!(write_err, AuthError::VaultKeyDamaged(_)));
    }
}
