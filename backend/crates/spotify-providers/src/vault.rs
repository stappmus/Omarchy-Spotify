//! Single authoritative owner-only XDG state store for credentials,
//! stable local device identity, backend config, bootstrap hint, confirmed
//! local resume preview, and local listening history.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use spotify_core::protocol::{BootstrapHint, CollectionEntry, ObservationMode, ResumePreview};
use spotify_native::Credentials;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[cfg(target_arch = "aarch64")]
const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(target_arch = "aarch64"))]
const O_NOFOLLOW: i32 = 0o400000;

fn current_euid() -> Option<u32> {
    fs::read_to_string("/proc/self/status").ok().and_then(|s| {
        s.lines()
            .find(|l| l.starts_with("Uid:"))
            .and_then(|l| l.split_whitespace().nth(2))
            .and_then(|v| v.parse::<u32>().ok())
    })
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredCredentials {
    pub schema_version: u16,
    pub username: String,
    pub auth_type: i32,
    pub auth_data: Vec<u8>,
}

impl fmt::Debug for StoredCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredentials")
            .field("schema_version", &self.schema_version)
            .field("username", &self.username)
            .field("auth_type", &self.auth_type)
            .field("auth_data", &"[redacted]")
            .finish()
    }
}

impl StoredCredentials {
    pub fn from_native(creds: &Credentials) -> Result<Self> {
        let username = creds
            .username
            .clone()
            .filter(|u| !u.is_empty())
            .context("reusable credentials missing username")?;
        Ok(Self {
            schema_version: 1,
            username,
            auth_type: creds.auth_type,
            auth_data: creds.auth_data.clone(),
        })
    }

    pub fn to_native(&self) -> Result<Credentials> {
        Ok(Credentials {
            username: Some(self.username.clone()),
            auth_type: self.auth_type,
            auth_data: self.auth_data.clone(),
        })
    }
}

/// RAII guard for a private `0700` temporary login staging directory.
/// Always deletes the directory on drop so cancelled futures or early returns
/// never leave credential material behind.
pub struct StagingGuard {
    path: PathBuf,
}

impl StagingGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistedConfig {
    pub schema_version: u16,
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub idle_shutdown_minutes: u32,
    pub observation_mode: ObservationMode,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            device_name: "Omarchy Spotify".to_string(),
            bitrate_kbps: 320,
            idle_shutdown_minutes: 15,
            observation_mode: ObservationMode::Automatic,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReceiverIdentity {
    schema_version: u16,
    device_id: String,
}

#[derive(Clone, Debug)]
pub struct CredentialVault {
    state_dir: PathBuf,
    cache_dir: PathBuf,
}

impl CredentialVault {
    pub fn new(state_dir: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            state_dir,
            cache_dir,
        }
    }

    pub fn default_paths() -> Self {
        let state_base = std::env::var_os("XDG_STATE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".local/state"));
        let cache_base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".cache"));
        Self::new(
            state_base.join("omarchy-spotify"),
            cache_base.join("omarchy-spotify"),
        )
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn audio_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("audio")
    }

    fn credentials_path(&self) -> PathBuf {
        self.state_dir.join("credentials.json")
    }

    fn v1_credentials_path(&self) -> PathBuf {
        self.state_dir.join("oauth").join("credentials.json")
    }

    fn receiver_path(&self) -> PathBuf {
        self.state_dir.join("receiver.json")
    }

    fn config_path(&self) -> PathBuf {
        self.state_dir.join("config.json")
    }

    fn bootstrap_path(&self) -> PathBuf {
        self.state_dir.join("bootstrap.json")
    }

    fn resume_path(&self) -> PathBuf {
        self.state_dir.join("resume.json")
    }

    fn local_history_path(&self) -> PathBuf {
        self.state_dir.join("local-history.json")
    }

    fn ensure_private_dir(dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            bail!("state directory must be a real directory, not a symlink");
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    /// Atomic `0600` write rejecting symlinks, cleaning up temp files on error,
    /// and syncing the parent directory after rename.
    fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
        let parent = path.parent().context("path has no parent")?;
        Self::ensure_private_dir(parent)?;
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            bail!("refusing to overwrite symlink at {}", path.display());
        }
        let mut nonce = [0u8; 8];
        rand::rng().fill_bytes(&mut nonce);
        let tmp_name = format!(
            ".{}.{}.tmp",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("state"),
            hex::encode(nonce)
        );
        let tmp_path = parent.join(tmp_name);
        let write_result = (|| -> Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
            fs::rename(&tmp_path, path)?;
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    fn read_checked(path: &Path) -> Result<Option<Vec<u8>>> {
        Self::read_open_checked(path, false)
    }

    fn read_private_checked(path: &Path) -> Result<Option<Vec<u8>>> {
        Self::read_open_checked(path, true)
    }

    /// Opens with `O_NOFOLLOW` and validates metadata on the open file
    /// descriptor (`fstat`) to eliminate pathname TOCTOU races (H17).
    fn read_open_checked(path: &Path, require_private: bool) -> Result<Option<Vec<u8>>> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            bail!("refusing to read non-regular file at {}", path.display());
        }
        if require_private {
            if (meta.mode() & 0o077) != 0 {
                bail!(
                    "refusing to read world/group-accessible credentials at {}",
                    path.display()
                );
            }
            let Some(uid) = current_euid() else {
                bail!("could not verify process EUID for credential read");
            };
            if meta.uid() != uid {
                bail!("refusing to read credentials owned by another UID");
            }
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    fn read_v1_credentials(&self) -> Option<StoredCredentials> {
        let v1_path = self.v1_credentials_path();
        let bytes = Self::read_private_checked(&v1_path).ok().flatten()?;
        let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let username = val["username"]
            .as_str()
            .filter(|s| !s.is_empty())?
            .to_string();
        let auth_type = if let Some(n) = val["auth_type"].as_i64() {
            n as i32
        } else {
            match val["auth_type"].as_str()? {
                "AUTHENTICATION_USER_PASS" => 0,
                "AUTHENTICATION_STORED_SPOTIFY_CREDENTIALS" => 1,
                "AUTHENTICATION_STORED_FACEBOOK_CREDENTIALS" => 2,
                "AUTHENTICATION_SPOTIFY_TOKEN" => 3,
                "AUTHENTICATION_FACEBOOK_TOKEN" => 4,
                _ => return None,
            }
        };
        let auth_data = if let Some(s) = val["auth_data"].as_str() {
            BASE64.decode(s).ok()?
        } else {
            let arr = val["auth_data"].as_array()?;
            arr.iter()
                .map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect::<Option<Vec<u8>>>()?
        };
        if auth_data.is_empty() {
            return None;
        }
        Some(StoredCredentials {
            schema_version: 1,
            username,
            auth_type,
            auth_data,
        })
    }

    /// Strictly read-only check whether stored credentials exist (v2 or migratable v1.1).
    pub fn inspect_has_credentials(&self) -> bool {
        if self.load_credentials().ok().flatten().is_some() {
            return true;
        }
        self.read_v1_credentials().is_some()
    }

    /// Strictly read-only alias for `inspect_has_credentials`.
    pub fn has_credentials(&self) -> bool {
        self.inspect_has_credentials()
    }

    /// Strictly read-only load of v2 credentials (never writes or migrates).
    pub fn load_credentials(&self) -> Result<Option<StoredCredentials>> {
        if let Some(bytes) = Self::read_private_checked(&self.credentials_path())? {
            let parsed: StoredCredentials = serde_json::from_slice(&bytes)?;
            return Ok(Some(parsed));
        }
        Ok(None)
    }

    /// Loads v2 credentials or performs a one-time migration from v1.1
    /// `$XDG_STATE_HOME/omarchy-spotify/oauth/credentials.json` and removes the
    /// legacy file once v2 storage succeeds (H17).
    pub fn load_or_migrate_credentials(&self) -> Result<Option<StoredCredentials>> {
        if let Some(parsed) = self.load_credentials()? {
            return Ok(Some(parsed));
        }
        if let Some(stored) = self.read_v1_credentials() {
            self.save_credentials(&stored)?;
            let _ = fs::remove_file(self.v1_credentials_path());
            return Ok(Some(stored));
        }
        Ok(None)
    }

    pub fn save_credentials(&self, creds: &StoredCredentials) -> Result<()> {
        let bytes = serde_json::to_vec(creds)?;
        Self::write_private_atomic(&self.credentials_path(), &bytes)
    }

    /// Attempts to delete all credential and account-scoped files, returning an
    /// aggregated error only after every removal has been attempted.
    pub fn clear_credentials(&self) -> Result<()> {
        let mut errors = Vec::new();
        for path in [
            self.credentials_path(),
            self.v1_credentials_path(),
            self.resume_path(),
            self.local_history_path(),
        ] {
            if let Err(e) = fs::remove_file(&path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                errors.push(format!("{}: {e}", path.display()));
            }
        }
        if let Err(e) = self.cleanup_abandoned_staging_dirs() {
            errors.push(format!("staging cleanup: {e}"));
        }
        if !errors.is_empty() {
            bail!("failed to clear credentials cleanly: {}", errors.join("; "));
        }
        Ok(())
    }

    /// Strictly read-only check of the persisted installation device ID.
    pub fn peek_device_id(&self) -> Option<String> {
        let bytes = Self::read_checked(&self.receiver_path()).ok().flatten()?;
        let rec = serde_json::from_slice::<ReceiverIdentity>(&bytes).ok()?;
        (rec.device_id.len() >= 16 && rec.device_id.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(rec.device_id)
    }

    /// Loads or generates a persistent installation-scoped Connect device ID,
    /// decoupled from display `device_name`.
    pub fn load_or_create_device_id(&self) -> Result<String> {
        if let Some(existing) = self.peek_device_id() {
            return Ok(existing);
        }
        let mut raw = [0u8; 20];
        rand::rng().fill_bytes(&mut raw);
        let device_id = hex::encode(raw);
        let rec = ReceiverIdentity {
            schema_version: 1,
            device_id: device_id.clone(),
        };
        let bytes = serde_json::to_vec(&rec)?;
        Self::write_private_atomic(&self.receiver_path(), &bytes)?;
        Ok(device_id)
    }

    pub fn load_config(&self) -> PersistedConfig {
        Self::read_checked(&self.config_path())
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, config: &PersistedConfig) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(config)?;
        Self::write_private_atomic(&self.config_path(), &bytes)
    }

    pub fn write_bootstrap(&self, hint: &BootstrapHint) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(hint)?;
        Self::write_private_atomic(&self.bootstrap_path(), &bytes)
    }

    pub fn load_resume(&self) -> Option<ResumePreview> {
        Self::read_checked(&self.resume_path())
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    }

    pub fn save_resume(&self, resume: &ResumePreview) -> Result<()> {
        let bytes = serde_json::to_vec(resume)?;
        Self::write_private_atomic(&self.resume_path(), &bytes)
    }

    pub fn load_local_history(&self) -> Vec<CollectionEntry> {
        Self::read_checked(&self.local_history_path())
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn append_local_history(&self, entry: CollectionEntry) -> Result<Vec<CollectionEntry>> {
        let mut history = self.load_local_history();
        history.retain(|existing| existing.item.uri != entry.item.uri);
        history.insert(0, entry);
        history.truncate(50);
        let bytes = serde_json::to_vec(&history)?;
        Self::write_private_atomic(&self.local_history_path(), &bytes)?;
        Ok(history)
    }

    pub fn clear_local_history(&self) -> Result<()> {
        if let Err(e) = fs::remove_file(self.local_history_path())
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        Ok(())
    }

    /// Creates a temporary private `0700` staging directory wrapped in an RAII
    /// guard that always deletes the directory when dropped.
    pub fn create_staging_dir(&self) -> Result<StagingGuard> {
        Self::ensure_private_dir(&self.state_dir)?;
        let mut nonce = [0u8; 8];
        rand::rng().fill_bytes(&mut nonce);
        let dir = self
            .state_dir
            .join(format!(".login-staging-{}", hex::encode(nonce)));
        Self::ensure_private_dir(&dir)?;
        Ok(StagingGuard { path: dir })
    }

    /// Removes any abandoned `.login-staging-*` directories left by a prior crash.
    pub fn cleanup_abandoned_staging_dirs(&self) -> Result<()> {
        let entries = match fs::read_dir(&self.state_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && s.starts_with(".login-staging-")
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        Ok(())
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_vault(name: &str) -> CredentialVault {
        let mut nonce = [0u8; 6];
        rand::rng().fill_bytes(&mut nonce);
        let root = std::env::temp_dir().join(format!(
            "omarchy-spotify-v2-test-{name}-{}",
            hex::encode(nonce)
        ));
        CredentialVault::new(root.join("state"), root.join("cache"))
    }

    #[test]
    fn device_id_persists_independently_of_config() {
        let vault = temp_vault("device-id");
        assert!(vault.peek_device_id().is_none());
        let id1 = vault.load_or_create_device_id().unwrap();
        let id2 = vault.load_or_create_device_id().unwrap();
        assert_eq!(id1, id2);
        assert_eq!(vault.peek_device_id().as_deref(), Some(id1.as_str()));
        assert_eq!(id1.len(), 40);
        let _ = fs::remove_dir_all(vault.state_dir().parent().unwrap());
    }

    #[test]
    fn credentials_round_trip_with_owner_only_permissions_and_redacted_debug() {
        let vault = temp_vault("creds");
        let stored = StoredCredentials {
            schema_version: 1,
            username: "tester".into(),
            auth_type: 1,
            auth_data: vec![1, 2, 3, 4],
        };
        let debug = format!("{stored:?}");
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("[1, 2, 3, 4]"));

        vault.save_credentials(&stored).unwrap();
        let mode = fs::metadata(vault.credentials_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let loaded = vault.load_credentials().unwrap().unwrap();
        assert_eq!(loaded.username, "tester");
        assert_eq!(loaded.auth_data, vec![1, 2, 3, 4]);
        vault.clear_credentials().unwrap();
        assert!(vault.load_credentials().unwrap().is_none());
        let _ = fs::remove_dir_all(vault.state_dir().parent().unwrap());
    }

    #[test]
    fn staging_guard_removes_directory_on_drop() {
        let vault = temp_vault("staging");
        let path = {
            let guard = vault.create_staging_dir().unwrap();
            assert!(guard.path().is_dir());
            guard.path().to_path_buf()
        };
        assert!(!path.exists());
        let _ = fs::remove_dir_all(vault.state_dir().parent().unwrap());
    }
}
