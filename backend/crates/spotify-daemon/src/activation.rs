//! Systemd user socket activation (`sd_listen_fds`) and fallback private Unix
//! socket listener binding with inode-checked cleanup.

use anyhow::{Context, Result, bail};
use std::fs;
use std::os::fd::FromRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener as StdUnixListener, UnixStream as StdUnixStream};
use std::path::{Path, PathBuf};
use tokio::net::UnixListener;

pub struct SocketGuard {
    path: Option<PathBuf>,
    bound_id: Option<(u64, u64)>,
    systemd_activated: bool,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if !self.systemd_activated
            && let (Some(path), Some((dev, ino))) = (&self.path, self.bound_id)
            && let Ok(meta) = fs::symlink_metadata(path)
            && meta.dev() == dev
            && meta.ino() == ino
        {
            let _ = fs::remove_file(path);
        }
    }
}

pub struct BoundSocket {
    pub listener: UnixListener,
    pub guard: SocketGuard,
}

pub fn default_socket_path() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    runtime.join("omarchy-spotify").join("daemon.sock")
}

/// Adopts a systemd socket-activated FD (`LISTEN_PID` + `LISTEN_FDS=1`) when
/// present and no explicit `--socket-path` override was supplied; otherwise
/// binds a private `0600` Unix socket at `socket_path`.
pub fn acquire_listener(explicit_path: Option<PathBuf>) -> Result<BoundSocket> {
    if explicit_path.is_none()
        && let Some(listener) = try_adopt_systemd_fd()?
    {
        return Ok(BoundSocket {
            listener,
            guard: SocketGuard {
                path: None,
                bound_id: None,
                systemd_activated: true,
            },
        });
    }

    let path = explicit_path.unwrap_or_else(default_socket_path);
    prepare_socket_path(&path)?;
    let std_listener = StdUnixListener::bind(&path)
        .with_context(|| format!("failed to bind Unix socket at {}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let meta = fs::symlink_metadata(&path)?;
    let bound_id = Some((meta.dev(), meta.ino()));
    std_listener.set_nonblocking(true)?;
    let listener = UnixListener::from_std(std_listener)?;
    Ok(BoundSocket {
        listener,
        guard: SocketGuard {
            path: Some(path),
            bound_id,
            systemd_activated: false,
        },
    })
}

fn prepare_socket_path(path: &Path) -> Result<()> {
    let parent = path.parent().context("socket path has no parent")?;
    let existed = parent.exists();
    fs::create_dir_all(parent)?;
    let meta = fs::symlink_metadata(parent)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!("socket parent directory must not be a symlink");
    }
    // Only restrict permissions on directories we just created or our own
    // dedicated `omarchy-spotify` runtime directory; never chmod shared dirs like /tmp.
    let is_dedicated = parent
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "omarchy-spotify");
    if !existed || is_dedicated {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    if let Ok(existing) = fs::symlink_metadata(path) {
        if !existing.file_type().is_socket() {
            bail!("refusing to replace non-socket path at {}", path.display());
        }
        if StdUnixStream::connect(path).is_ok() {
            bail!(
                "Unix socket at {} is already in use by another active daemon",
                path.display()
            );
        }
        fs::remove_file(path)
            .with_context(|| format!("failed to remove stale Unix socket at {}", path.display()))?;
    }
    Ok(())
}

fn try_adopt_systemd_fd() -> Result<Option<UnixListener>> {
    let Ok(listen_pid) = std::env::var("LISTEN_PID") else {
        return Ok(None);
    };
    let Ok(listen_fds) = std::env::var("LISTEN_FDS") else {
        return Ok(None);
    };
    let pid: u32 = listen_pid.parse().unwrap_or(0);
    let count: i32 = listen_fds.parse().unwrap_or(0);
    if pid != std::process::id() || count == 0 {
        return Ok(None);
    }
    if count != 1 {
        bail!("expected exactly 1 systemd listen FD (got {count})");
    }
    // Per sd_listen_fds(3), inherited descriptors start at FD 3.
    const SD_LISTEN_FDS_START: i32 = 3;
    // SAFETY: systemd passed FD 3 to this exact PID with LISTEN_FDS=1, and we
    // consume it exactly once during startup.
    let std_listener = unsafe { StdUnixListener::from_raw_fd(SD_LISTEN_FDS_START) };
    std_listener
        .local_addr()
        .context("inherited systemd FD 3 is not a valid Unix domain socket")?;
    std_listener
        .set_nonblocking(true)
        .context("failed to set inherited systemd socket nonblocking")?;
    let listener = UnixListener::from_std(std_listener)?;
    Ok(Some(listener))
}
