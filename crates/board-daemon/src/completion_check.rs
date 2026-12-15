//! Optional, daemon-owned validation before an explicit successful completion.

use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use board_core::config::{CompletionCheck, Config};
use board_core::db::Db;
use board_core::model::{Card, Run};
use board_core::{Error, Result};

const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

fn command_config(config: &Config) -> Result<&CompletionCheck> {
    config
        .completion_check
        .as_ref()
        .filter(|cfg| {
            cfg.argv
                .first()
                .is_some_and(|exe| Path::new(exe).is_absolute())
        })
        .ok_or_else(|| {
            Error::InvalidState("completion check requires a configured absolute executable".into())
        })
}

/// Capture only a standalone line from the card description, never a comment,
/// mutable live card field or caller-provided completion argument.
pub(crate) fn key_for_run(
    config: &Config,
    db: &Db,
    card: &Card,
    column: i64,
) -> Result<Option<String>> {
    // A retry (or re-entry to the same stage) must not weaken a policy that
    // already governed that card. `list_runs` is sorted by ascending id.
    let runs = db.list_runs(card.id)?;
    if let Some(key) = runs
        .iter()
        .rev()
        .filter(|run| run.column_id == column)
        .find_map(|run| run.launch_spec.as_ref()?.completion_key())
    {
        // Never drop a captured requirement on retry, but do not enqueue a
        // run that cannot complete because its verifier is not configured.
        command_config(config)?;
        return Ok(Some(key.to_owned()));
    }
    if config.completion_check.is_none() {
        return Ok(None);
    }
    let mut key = None;
    for line in card.description.lines().map(str::trim) {
        let arg = if let Some(arg) = line.strip_prefix("Completion check:") {
            arg
        } else if let Some(scoped) = line.strip_prefix("Completion check [") {
            let (id, arg) = scoped.split_once("]:").ok_or_else(|| {
                Error::BadRequest("expected Completion check [<column id>]: <key>".into())
            })?;
            let parsed = id
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && n.to_string() == id);
            match parsed {
                None => {
                    return Err(Error::BadRequest(
                        "completion check column id must be a positive decimal".into(),
                    ))
                }
                Some(id) if id != column => continue,
                Some(_) => arg,
            }
        } else {
            continue;
        };
        let arg = arg.trim();
        if key.is_some()
            || arg.len() > 128
            || !arg
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !arg
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_./".contains(&c))
        {
            return Err(Error::BadRequest(
                "expected one valid Completion check key for this stage".into(),
            ));
        }
        key = Some(arg.to_owned());
    }
    if key.is_some() {
        command_config(config)?;
    } else if config
        .completion_check
        .as_ref()
        .is_some_and(|cfg| cfg.columns.contains(&column))
    {
        return Err(Error::BadRequest(
            "this column requires a Completion check key on the card".into(),
        ));
    }
    Ok(key)
}

/// No scheduler or SQLite lock is held while the local verifier runs. Only
/// pass the dispatch key and exact open-run identity; runner output stays private.
pub(crate) fn verify(config: &Config, run: &Run, key: &str) -> Result<()> {
    let cfg = command_config(config)?;
    let (exe, args) = cfg
        .argv
        .split_first()
        .ok_or_else(|| Error::InvalidState("completion check executable is missing".into()))?;
    let deadline = Instant::now() + CHECK_TIMEOUT;
    let mut child = Command::new(exe)
        .args(args)
        .arg(key)
        .args([
            "--card",
            &run.card_id.to_string(),
            "--run",
            &run.id.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::InvalidState(format!("completion check could not start: {e}")))?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) if status.code() == Some(1) => {
                return Err(Error::InvalidState(format!("completion check not met for {key} (card {}, run {}); record the required evidence and retry", run.card_id, run.id)));
            }
            Ok(Some(status)) => {
                return Err(Error::InvalidState(format!(
                    "completion check failed to read evidence ({status})"
                )))
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::InvalidState(
                    "completion check did not complete; verify the configured checker and retry"
                        .into(),
                ));
            }
        }
    }
}
