use super::BOARD_BIN;
use board_core::client::{BoardClient, UnixClient};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

struct Fixture {
    dir: tempfile::TempDir,
    socket: PathBuf,
    db: PathBuf,
    config: PathBuf,
    lock: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let public = root.join("public");
        fs::create_dir(&public).unwrap();
        let entry = public.join("board");
        fs::write(&entry, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();
        // This alias is deliberately in a different directory from the lock.
        let alias = root.join("public-alias");
        symlink(&entry, &alias).unwrap();
        let config = root.join("config.toml");
        fs::write(
            &config,
            format!(
                "[daemon]\nspawner = \"local\"\ntui_reader_gate = true\npublic_cli_path = {}\n",
                serde_json::to_string(&alias).unwrap()
            ),
        )
        .unwrap();
        Self {
            socket: root.join("b.sock"),
            db: root.join("private.db"),
            lock: public.join(".board-reader.lock"),
            config,
            dir,
        }
    }

    fn board(&self, args: &[&str]) -> Output {
        Command::new(BOARD_BIN)
            .args(args)
            .current_dir(self.dir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.dir.path())
            .env("BOARD_SOCKET", &self.socket)
            .env("BOARD_DB", &self.db)
            .env("BOARD_LOG_DIR", self.dir.path().join("logs"))
            .env("HERDR_BOARD_CONFIG", &self.config)
            .output()
            .expect("run isolated Board CLI")
    }

    fn stderr(output: &Output) -> Value {
        assert!(output.stdout.is_empty());
        serde_json::from_slice(&output.stderr).expect("one JSON error")
    }

    fn no_runtime_artifacts(&self) {
        assert!(!self.socket.exists(), "TUI created a private socket");
        assert!(!self.db.exists(), "TUI created a private DB");
        assert!(!self.dir.path().join("logs").exists(), "started boardd");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // A regression/mutation can accidentally start the private daemon.
        // Stop only through the exact socket owned by this test.
        if let Ok(mut client) = UnixClient::connect(&self.socket) {
            let _ = client.call("daemon.stop", serde_json::json!({}));
            let deadline = Instant::now() + Duration::from_secs(2);
            while self.socket.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn direct_tui_refuses_before_connecting_when_public_lock_is_exclusive() {
    let f = Fixture::new();
    let lock = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&f.lock)
        .unwrap();
    // SAFETY: the descriptor belongs to the live `lock` File for this test.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let output = f.board(&["--json", "--board", "main", "tui"]);
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    assert_eq!(Fixture::stderr(&output)["error"]["code"], 75);
    f.no_runtime_artifacts();
    assert!(!f.dir.path().join(".board-reader.lock").exists());
}

#[test]
fn direct_tui_fails_closed_if_public_lock_is_a_symlink() {
    let f = Fixture::new();
    let target = f.dir.path().join("sentinel");
    fs::write(&target, b"do not touch").unwrap();
    symlink(&target, &f.lock).unwrap();
    let output = f.board(&["--json", "tui"]);
    assert_eq!(output.status.code(), Some(64), "{output:?}");
    let error = Fixture::stderr(&output);
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Board reader lock"));
    f.no_runtime_artifacts();
    assert_eq!(fs::read(&target).unwrap(), b"do not touch");
}

#[test]
fn enabled_tui_requires_an_existing_public_entrypoint() {
    let f = Fixture::new();
    for contents in [
        "[daemon]\ntui_reader_gate = true\n".to_string(),
        "[daemon]\ntui_reader_gate = true\npublic_cli_path = \"relative/board\"\n".to_string(),
        format!(
            "[daemon]\ntui_reader_gate = true\npublic_cli_path = {}\n",
            serde_json::to_string(&f.dir.path().join(Path::new("missing"))).unwrap()
        ),
    ] {
        fs::write(&f.config, contents).unwrap();
        let output = f.board(&["--json", "tui"]);
        assert_eq!(output.status.code(), Some(64), "{output:?}");
        let error = Fixture::stderr(&output);
        assert!(error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("public_cli_path"));
        f.no_runtime_artifacts();
    }
}
