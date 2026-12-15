//! Opt-in shared maintenance lock for the plugin's direct TUI entrypoint.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

use anyhow::{ensure, Context, Result};
use board_core::config::RootConfig;

/// Matches the public reader gate's temporary failure process status.
pub(crate) const BUSY_EXIT_CODE: i32 = 75;

#[derive(Debug)]
pub(crate) struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Board maintenance: TUI startup is paused")
    }
}

impl std::error::Error for Busy {}

/// Open the same lock file as the public wrapper, and keep it locked by
/// retaining the returned File through the entire interactive TUI lifetime.
pub(crate) fn acquire() -> Result<Option<File>> {
    let settings = RootConfig::load()?.daemon;
    if !settings.tui_reader_gate {
        return Ok(None);
    }
    let public = settings
        .public_cli_path
        .context("daemon.tui_reader_gate requires daemon.public_cli_path")?;
    ensure!(
        public.is_absolute(),
        "daemon.public_cli_path must be absolute for the TUI reader gate"
    );
    // Match the wrapper's entry.resolve().parent, including symlinks whose
    // names live in a different directory. Do not infer the path from cwd.
    let public = fs::canonicalize(&public).context("resolving daemon.public_cli_path")?;
    let entry = fs::metadata(&public).context("reading daemon.public_cli_path")?;
    ensure!(
        entry.is_file() && entry.mode() & 0o111 != 0,
        "daemon.public_cli_path must name an executable file"
    );
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        // Follow the public gate's lock validation, and never retain this
        // descriptor in a boardd child started by this TUI.
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(public.with_file_name(".board-reader.lock"))
        .context("opening the Board reader lock")?;
    let metadata = lock.metadata().context("reading the Board reader lock")?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_file()
            && metadata.uid() == uid
            && metadata.nlink() == 1
            && metadata.mode() & 0o077 == 0,
        "unsafe Board reader lock file"
    );
    // SAFETY: the lock owns this live descriptor, and flock does not close it.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            return Err(Busy.into());
        }
        return Err(error).context("acquiring the Board reader lock");
    }
    Ok(Some(lock))
}
