//! Registration and observational reconciliation for board-managed Pi runs.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use board_core::db::{ManagedPiIdentity, ManagedPiMismatch};
use board_core::protocol::{BoardChangedReason, RegisterManagedPiParams};
use board_core::Result;

use crate::process_identity::{self, Confirmation, Identity, Mismatch, Observation};
use crate::state::Daemon;

pub(crate) fn register(d: &Arc<Daemon>, params: RegisterManagedPiParams) -> Result<bool> {
    // Do not guess before promotion, accept local/non-Herdr runs, or fall back
    // to a caller-supplied socket when the exact active placement is unknown.
    let socket = {
        let sched = d.sched.lock().unwrap();
        let Some(run) = sched.active.get(&params.run_id) else {
            return Ok(false);
        };
        if run.is_local || run.pane_id.as_deref() != Some(params.pane_id.as_str()) {
            return Ok(false);
        }
        let Some(socket) = run.handle.herdr_socket.clone() else {
            return Ok(false);
        };
        socket
    };
    let Some(socket_text) = socket.to_str() else {
        return Ok(false);
    };
    {
        let run = d.store.lock().get_run(params.run_id)?;
        if run.harness != "pi" || run.system_prompt_snapshot.is_none() || run.ended_at.is_some() {
            return Ok(false);
        }
    }
    let Observation::Live(process) = process_identity::observe(params.pid) else {
        return Ok(false);
    };
    let Some(pane) = crate::herdr_conn::connect_checked(&socket)
        .ok()
        .and_then(|mut client| client.pane_get(&params.pane_id).ok().flatten())
    else {
        return Ok(false);
    };
    if pane.pane_id != params.pane_id
        || pane.terminal_id.is_empty()
        || pane.agent.as_deref() != Some("pi")
        || process_identity::observe(params.pid) != Observation::Live(process.clone())
    {
        return Ok(false);
    }
    let report = ManagedPiIdentity {
        run_id: params.run_id,
        herdr_socket: socket_text.into(),
        pane_id: pane.pane_id,
        terminal_id: pane.terminal_id,
        pid: process.pid,
        generation: process.generation,
        mismatch: None,
    };
    let db = d.store.lock();
    Ok(db.bind_managed_pi_identity(&report)?
        || db.managed_pi_identity(report.run_id)? == Some(report))
}

/// Only the spawner's authorized reuse path calls this. Check the same live
/// terminal and OS lifetime again; never reconstruct identity from its name.
pub(crate) fn inherit(
    mut from: ManagedPiIdentity,
    next_run: i64,
    socket: &Path,
    pane_id: &str,
) -> Option<ManagedPiIdentity> {
    if from.mismatch.is_some()
        || Some(from.herdr_socket.as_str()) != socket.to_str()
        || from.pane_id != pane_id
    {
        return None;
    }
    let mut client = crate::herdr_conn::connect_checked(socket).ok()?;
    let pane = client.pane_get(pane_id).ok()??;
    if pane.pane_id != from.pane_id
        || pane.terminal_id != from.terminal_id
        || pane.agent.as_deref() != Some("pi")
        || process_identity::observe(from.pid)
            != Observation::Live(Identity {
                pid: from.pid,
                generation: from.generation.clone(),
            })
    {
        return None;
    }
    from.run_id = next_run;
    Some(from)
}

pub(crate) fn reconcile<'a>(
    d: &Arc<Daemon>,
    socket: &Path,
    watched: impl Iterator<Item = (&'a str, Option<&'a str>, i64)>,
    checks: &mut HashMap<i64, Confirmation>,
) {
    // A sample is consecutive only for bindings verified in both snapshots.
    let mut previous = std::mem::take(checks);
    for (pane, terminal, run_id) in watched {
        let Ok(Some(report)) = d.store.lock().managed_pi_identity(run_id) else {
            continue;
        };
        if report.mismatch.is_some()
            || Some(report.herdr_socket.as_str()) != socket.to_str()
            || report.pane_id != pane
        {
            continue;
        }
        if terminal != Some(report.terminal_id.as_str()) {
            // Unknown: fail closed and break the consecutive-sample chain.
            tracing::debug!(
                run_id,
                "managed Pi terminal identity missing or no longer matches"
            );
            continue;
        }
        let expected = Identity {
            pid: report.pid,
            generation: report.generation.clone(),
        };
        let mut check = previous.remove(&run_id).unwrap_or_default();
        let confirmation = check.sample(&expected, process_identity::observe(report.pid));
        checks.insert(run_id, check);
        let reason = match confirmation {
            Some(Mismatch::Gone) => ManagedPiMismatch::Gone,
            Some(Mismatch::Replaced(_)) => ManagedPiMismatch::Replaced,
            None => continue,
        };
        let board_card = {
            let db = d.store.lock();
            match db.mark_managed_pi_mismatch(&report, reason) {
                Ok(Some(card_id)) => db.require_card(card_id).ok(),
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(run_id, %error, "could not record managed Pi mismatch");
                    None
                }
            }
        };
        if let Some(card) = board_card {
            d.emit_changed_board(
                BoardChangedReason::CommentAdded,
                card.board_id,
                Some(card.id),
                None,
            );
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use board_core::db::{Db, EnqueueRun};
    use board_core::protocol::{CardCreateParams, CardStatus};

    #[test]
    fn dead_managed_process_is_recorded_after_two_bound_snapshots_without_finalizing() {
        let db = Db::open_in_memory().unwrap();
        let card = db
            .create_card(&CardCreateParams {
                title: "Pi test".into(),
                ..Default::default()
            })
            .unwrap();
        let run = db
            .enqueue_run_uow(&EnqueueRun {
                card_id: card.id,
                column_id: card.column_id,
                harness: "pi",
                argv_json: "[]",
                system_prompt_snapshot: Some("fixture"),
                prompt_snapshot: "fixture",
                launch_spec_json: None,
                session_id: None,
                session: None,
            })
            .unwrap();
        db.promote_run_uow(run.id, Some("w1"), Some("w1:p1"), None)
            .unwrap();
        let d = crate::testkit::daemon().db(db).build_daemon();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id();
        let observed = process_identity::observe(pid);
        let live = if let Observation::Live(identity) = observed {
            d.store.lock().bind_managed_pi_identity(&ManagedPiIdentity {
                run_id: run.id,
                herdr_socket: "/tmp/fixture.sock".into(),
                pane_id: "w1:p1".into(),
                terminal_id: "t1".into(),
                pid,
                generation: identity.generation,
                mismatch: None,
            })
        } else {
            Ok(false)
        };
        let mut checks = HashMap::new();
        let sample = |checks: &mut HashMap<i64, Confirmation>, terminal| {
            reconcile(
                &d,
                Path::new("/tmp/fixture.sock"),
                [("w1:p1", terminal, run.id)].into_iter(),
                checks,
            )
        };
        sample(&mut checks, Some("t1"));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(live.unwrap());
        let marker = || {
            d.store
                .lock()
                .managed_pi_identity(run.id)
                .unwrap()
                .unwrap()
                .mismatch
        };
        assert_eq!(marker(), None);
        sample(&mut checks, Some("t1"));
        assert_eq!(marker(), None);
        sample(&mut checks, None);
        sample(&mut checks, Some("t1"));
        assert_eq!(marker(), None);
        sample(&mut checks, Some("other-terminal"));
        sample(&mut checks, Some("t1"));
        assert_eq!(marker(), None);
        sample(&mut checks, Some("t1"));
        assert_eq!(marker().as_deref(), Some("gone"));
        let db = d.store.lock();
        assert!(db.get_run(run.id).unwrap().ended_at.is_none());
        assert_eq!(
            db.require_card(card.id).unwrap().status,
            CardStatus::Running
        );
        assert_eq!(db.list_comments(card.id).unwrap().len(), 1);
    }
}
