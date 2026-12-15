//! The `run.done` / `pane_exited` acceptance matrix: which reports a queued or
//! active run accepts, which it refuses without mutating anything, and the
//! open-run guards on retry and column deletion.

use super::*;

#[test]
fn run_done_reports_a_missing_card_before_the_absent_run() {
    let d = test_daemon(Config::default());

    let err =
        handle_request(&d, "run.done", json!({"card_id": 9999, "outcome": "ok"})).unwrap_err();

    assert_eq!(err.to_string(), "not found: card 9999");
}

#[test]
fn run_done_guides_an_idle_manual_card_to_move_instead() {
    let d = test_daemon(Config::default());
    let card = d
        .store
        .lock()
        .create_card(&CardCreateParams {
            title: "manual handoff".into(),
            ..Default::default()
        })
        .unwrap();

    let err =
        handle_request(&d, "run.done", json!({"card_id": card.id, "outcome": "ok"})).unwrap_err();

    assert_eq!(
        err.to_string(),
        format!(
            "not found: no active run for card {}; manual column: close via board move {} <column>",
            card.id, card.id
        )
    );
}

#[test]
fn run_done_ok_without_target_column_marks_card_done() {
    let d = test_daemon(Config::default());
    let (card_id, run_id) = {
        let db = d.store.lock();
        let card = db
            .create_card(&CardCreateParams {
                title: "confirm me".into(),
                ..Default::default()
            })
            .unwrap();
        let run = db
            .enqueue_run_uow(&EnqueueRun {
                card_id: card.id,
                column_id: card.column_id,
                harness: "pi",
                argv_json: "[]",
                prompt_snapshot: "p",
                system_prompt_snapshot: None,
                launch_spec_json: None,
                session_id: None,
                session: None,
            })
            .unwrap();
        db.promote_run_uow(run.id, Some("w1"), Some("p1"), None)
            .unwrap();
        // Simulate the pre-confirmation state: awaiting human review.
        db.set_card_awaiting(card.id, AwaitingReason::AgentDone)
            .unwrap();
        (card.id, run.id)
    };

    let res = handle_request(&d, "run.done", json!({"card_id": card_id, "outcome": "ok"})).unwrap();

    // The seed Todo column has no on_success target: confirmed completion
    // lands on `done` (not `idle`), clearing the awaiting reason.
    assert_eq!(res["run"]["id"], run_id);
    assert_eq!(res["run"]["outcome"], "ok");
    assert_eq!(res["card"]["status"], "done");
    assert!(res["card"]["awaiting_reason"].is_null());
}

#[test]
fn run_done_checks_the_dispatched_key_and_exact_run_before_finalizing() {
    let tmp = tempfile::tempdir().unwrap();
    let receipt = tmp.path().join("receipt");
    let config = Config::from_toml(&format!(
        r#"[completion_check]
        argv = ["/bin/sh", "-c", 'test "$1" = pilot/KT-0069 && test "$2" = --card && test "$4" = --run && read -r proof < "$0" && test "$proof" = "$3/$5"', "{}"]"#,
        receipt.display()
    )).unwrap();
    let d = test_daemon(config);
    let card = d
        .store
        .lock()
        .create_card(&CardCreateParams {
            title: "draft".into(),
            description: Some("Completion check: pilot/KT-0069\nReview the draft".into()),
            ..Default::default()
        })
        .unwrap();
    let run = crate::dispatch::enqueue_run(&d, card.id, card.column_id, false).unwrap();
    d.store
        .lock()
        .promote_run_uow(run.id, Some("w1"), Some("p1"), None)
        .unwrap();
    handle_request(
        &d,
        "card.update",
        json!({"id": card.id, "description": "Edited after dispatch"}),
    )
    .unwrap();
    let done = json!({"card_id": card.id, "run_id":run.id, "outcome":"ok"});
    std::fs::write(&receipt, format!("{}/{}\n", card.id, run.id + 1)).unwrap();
    let error = handle_request(&d, "run.done", done.clone()).unwrap_err();
    assert!(error.to_string().contains("completion check not met"));
    assert_eq!(
        d.store
            .lock()
            .open_run_for_card(card.id)
            .unwrap()
            .unwrap()
            .id,
        run.id
    );
    std::fs::write(&receipt, format!("{}/{}\n", card.id, run.id)).unwrap();
    let result = handle_request(&d, "run.done", done).unwrap();
    assert_eq!(result["run"]["outcome"], "ok");
}

#[test]
fn disabled_check_does_not_parse_text_as_a_marker() {
    let d = test_daemon(Config::default());
    let card = d
        .store
        .lock()
        .create_card(&CardCreateParams {
            title: "describe the feature".into(),
            description: Some("Completion check: <key>".into()),
            ..Default::default()
        })
        .unwrap();
    let run = crate::dispatch::enqueue_run(&d, card.id, card.column_id, false).unwrap();
    assert_eq!(run.launch_spec.unwrap().completion_key(), None);
}

#[test]
fn completion_check_is_opt_in_and_failure_outcome_stays_available() {
    let config =
        Config::from_toml("[completion_check]\nargv = [\"/nonexistent/checker\"]").unwrap();
    let d = test_daemon(config);
    let run_for = |description: &str| {
        let card = d
            .store
            .lock()
            .create_card(&CardCreateParams {
                title: "draft".into(),
                description: Some(description.into()),
                ..Default::default()
            })
            .unwrap();
        let run = crate::dispatch::enqueue_run(&d, card.id, card.column_id, false).unwrap();
        d.store
            .lock()
            .promote_run_uow(run.id, Some("w1"), Some("p1"), None)
            .unwrap();
        (card.id, run.id)
    };
    let (card, run) = run_for("Completion check [9999]: pilot/KT-0069");
    let result = handle_request(
        &d,
        "run.done",
        json!({"card_id":card,"run_id":run,"outcome":"ok"}),
    )
    .unwrap();
    assert_eq!(result["run"]["outcome"], "ok");
    let (card, run) = run_for("Completion check: pilot/KT-0069");
    let error = handle_request(
        &d,
        "run.done",
        json!({"card_id":card,"run_id":run,"outcome":"ok"}),
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("completion check could not start"));
    let result = handle_request(
        &d,
        "run.done",
        json!({"card_id":card,"run_id":run,"outcome":"fail"}),
    )
    .unwrap();
    assert_eq!(result["run"]["outcome"], "fail");
    handle_request(
        &d,
        "card.update",
        json!({"id":card,"description":"removed marker"}),
    )
    .unwrap();
    handle_request(&d, "run.retry", json!({"card_id":card})).unwrap();
    let next = d.store.lock().open_run_for_card(card).unwrap().unwrap();
    assert_eq!(
        next.launch_spec.unwrap().completion_key(),
        Some("pilot/KT-0069")
    );
}

#[test]
fn disabling_checker_does_not_waive_captured_key_or_queue_unfinishable_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("board.db");
    let start = |config| {
        crate::testkit::daemon()
            .db(board_core::db::Db::open(&path).unwrap())
            .config(config)
            .db_path(path.clone())
            .build_daemon()
    };
    let enabled = start(Config::from_toml("[completion_check]\nargv = [\"/bin/true\"]").unwrap());
    let card = enabled
        .store
        .lock()
        .create_card(&CardCreateParams {
            title: "protected after restart".into(),
            description: Some("Completion check: task".into()),
            ..Default::default()
        })
        .unwrap();
    let run = crate::dispatch::enqueue_run(&enabled, card.id, card.column_id, false).unwrap();
    enabled
        .store
        .lock()
        .promote_run_uow(run.id, Some("w1"), Some("p1"), None)
        .unwrap();
    drop(enabled);

    let disabled = start(Config::default());
    let done = |outcome| {
        handle_request(
            &disabled,
            "run.done",
            json!({"card_id":card.id, "run_id":run.id, "outcome":outcome}),
        )
    };
    assert!(done("ok")
        .unwrap_err()
        .to_string()
        .contains("configured absolute executable"));
    assert!(disabled
        .store
        .lock()
        .get_run(run.id)
        .unwrap()
        .ended_at
        .is_none());
    done("fail").unwrap();
    let err = handle_request(&disabled, "run.retry", json!({"card_id":card.id})).unwrap_err();
    assert!(err.to_string().contains("configured absolute executable"));
    let db = disabled.store.lock();
    assert!(db.open_run_for_card(card.id).unwrap().is_none());
    assert_eq!(db.list_runs(card.id).unwrap().len(), 1);
    let saved = db.get_run(run.id).unwrap();
    assert_eq!(saved.outcome, Some(RunOutcome::Fail));
    assert_eq!(saved.launch_spec.unwrap().completion_key(), Some("task"));
}

#[test]
fn checked_completion_returns_same_success_without_replaying_effects() {
    let config = Config::from_toml("[completion_check]\nargv = [\"/bin/true\"]").unwrap();
    let d = test_daemon(config);
    let card = d
        .store
        .lock()
        .create_card(&CardCreateParams {
            title: "two passing checks".into(),
            description: Some("Completion check: task".into()),
            ..Default::default()
        })
        .unwrap();
    let target = d
        .store
        .lock()
        .create_column(&ColumnCreateParams {
            name: "Next stage".into(),
            trigger: Some(Trigger::Auto),
            ..Default::default()
        })
        .unwrap();
    handle_request(
        &d,
        "column.update",
        json!({"id":card.column_id,"on_success_column_id":target.id}),
    )
    .unwrap();
    let run = crate::dispatch::enqueue_run(&d, card.id, card.column_id, false).unwrap();
    d.store
        .lock()
        .promote_run_uow(run.id, Some("w1"), Some("p1"), None)
        .unwrap();

    // Both callers verified the same run while it was open. Serialize just
    // their finalization claims to exercise the race without timing sleeps.
    crate::completion_check::verify(&d.config, &run, "task").unwrap();
    crate::completion_check::verify(&d.config, &run, "task").unwrap();
    let (winner, advanced) = crate::dispatch::finalize_checked_completion(
        &d,
        run.id,
        Some("winner".into()),
        false,
        true,
    )
    .unwrap();
    assert_eq!(winner.outcome, Some(RunOutcome::Ok));
    assert_eq!(advanced.column_id, target.id);
    let before = d.store.lock().list_comments(card.id).unwrap().len();
    let (duplicate, unchanged) = crate::dispatch::finalize_checked_completion(
        &d,
        run.id,
        Some("not stored".into()),
        false,
        true,
    )
    .unwrap();
    assert_eq!(duplicate.id, winner.id);
    assert_eq!(duplicate.outcome, winner.outcome);
    assert_eq!(duplicate.result_summary.as_deref(), Some("winner"));
    assert_eq!(unchanged.column_id, target.id);
    let db = d.store.lock();
    assert_eq!(db.list_comments(card.id).unwrap().len(), before);
    assert_eq!(db.list_runs(card.id).unwrap().len(), 2);
}

#[test]
fn missing_next_stage_key_does_not_prevent_current_run_from_finishing() {
    let config =
        Config::from_toml("[completion_check]\nargv = [\"/bin/true\"]\ncolumns = [2]").unwrap();
    let d = test_daemon(config);
    let target = d
        .store
        .lock()
        .create_column(&ColumnCreateParams {
            name: "Required design review".into(),
            trigger: Some(Trigger::Auto),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(target.id, 2, "required column in test config must match");
    let (card, run) = add_run_with_pane(&d, Some("p1"));
    let source = d.store.lock().require_card(card).unwrap().column_id;
    handle_request(
        &d,
        "column.update",
        json!({"id":source,"on_fail_column_id":target.id}),
    )
    .unwrap();
    let result = handle_request(
        &d,
        "run.done",
        json!({"card_id":card,"run_id":run,"outcome":"fail"}),
    )
    .unwrap();
    assert_eq!(result["run"]["outcome"], "fail");
    assert_eq!(result["card"]["status"], "failed");
    let db = d.store.lock();
    assert!(db.open_run_for_card(card).unwrap().is_none());
    assert!(db
        .list_comments(card)
        .unwrap()
        .iter()
        .any(|c| c.body.contains("auto-hop suppressed")));
}

#[test]
fn a_completion_check_cannot_override_a_concurrent_cancel_move_or_failure() {
    use std::time::{Duration, Instant};

    for action in ["cancel", "move", "fail"] {
        let tmp = tempfile::tempdir().unwrap();
        let config = Config::from_toml(&format!(r#"[completion_check]
argv = ["/bin/sh", "-c", ': > "$0/start"; while [ ! -f "$0/release" ]; do sleep 0.01; done', "{}"]"#, tmp.path().display())).unwrap();
        let d = test_daemon(config);
        let card = d
            .store
            .lock()
            .create_card(&CardCreateParams {
                title: "check races cancellation".into(),
                description: Some("Completion check: task".into()),
                ..Default::default()
            })
            .unwrap();
        let run = crate::dispatch::enqueue_run(&d, card.id, card.column_id, false).unwrap();
        d.store
            .lock()
            .promote_run_uow(run.id, Some("w1"), Some("p1"), None)
            .unwrap();
        let notifier = d.clone();
        let handle = std::thread::spawn(move || {
            handle_request(
                &notifier,
                "run.done",
                json!({"card_id":card.id,"run_id":run.id,"outcome":"ok"}),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !tmp.path().join("start").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(tmp.path().join("start").exists());
        let moved = if action == "move" {
            let target = d
                .store
                .lock()
                .create_column(&ColumnCreateParams {
                    name: "Moved during check".into(),
                    ..Default::default()
                })
                .unwrap();
            handle_request(&d, "card.move", json!({"id":card.id,"column_id":target.id})).unwrap();
            Some(target.id)
        } else {
            if action == "cancel" {
                handle_request(&d, "run.cancel", json!({"card_id":card.id})).unwrap();
            } else {
                handle_request(
                    &d,
                    "run.done",
                    json!({"card_id":card.id,"run_id":run.id,"outcome":"fail"}),
                )
                .unwrap();
            }
            None
        };
        std::fs::write(tmp.path().join("release"), "").unwrap();
        let err = handle.join().unwrap().unwrap_err();
        let db = d.store.lock();
        if let Some(column) = moved {
            assert!(err.to_string().contains("moved while run"));
            assert_eq!(db.require_card(card.id).unwrap().column_id, column);
            assert_eq!(db.get_run(run.id).unwrap().outcome, None);
        } else {
            assert!(err.to_string().contains("ended before this completion"));
            assert_eq!(
                db.get_run(run.id).unwrap().outcome,
                Some(if action == "cancel" {
                    RunOutcome::Cancelled
                } else {
                    RunOutcome::Fail
                })
            );
        }
    }
}

#[test]
fn run_done_accepts_matching_queued_configured_run_before_pane_registration() {
    let mut config = Config::default();
    config.harness.insert(
        "custom".into(),
        HarnessDef {
            argv: vec!["custom-agent".into()],
            ..Default::default()
        },
    );
    let d = test_daemon(config);
    let (card_id, run_id, target_id) = {
        let db = d.store.lock();
        let target = db
            .create_column(&ColumnCreateParams {
                name: "pre-registration target".into(),
                ..Default::default()
            })
            .unwrap();
        let source = db
            .create_column(&ColumnCreateParams {
                name: "pre-registration source".into(),
                trigger: Some(Trigger::Auto),
                on_success_column_id: Some(target.id),
                ..Default::default()
            })
            .unwrap();
        let card = db
            .create_card(&CardCreateParams {
                title: "done before pane registration".into(),
                column_id: Some(source.id),
                harness: Some("custom".into()),
                ..Default::default()
            })
            .unwrap();
        let run = db
            .enqueue_run_uow(&EnqueueRun {
                card_id: card.id,
                column_id: source.id,
                harness: "custom",
                argv_json: "[]",
                prompt_snapshot: "p",
                system_prompt_snapshot: None,
                launch_spec_json: None,
                session_id: None,
                session: None,
            })
            .unwrap();
        // The configured runner can report board done before the daemon
        // registers the spawned pane, so this is an open queued run.
        (card.id, run.id, target.id)
    };

    let result = handle_request(
        &d,
        "run.done",
        json!({
            "card_id": card_id,
            "run_id": run_id,
            "outcome": "ok",
            "summary": "completed before pane registration"
        }),
    )
    .unwrap();

    assert_eq!(result["run"]["id"], run_id);
    assert_eq!(result["run"]["outcome"], "ok");
    assert_eq!(
        result["run"]["result_summary"],
        "completed before pane registration"
    );
    assert_eq!(result["card"]["column_id"], target_id);
    assert_eq!(result["card"]["status"], "idle");

    // A late pane-exit callback must not turn the already-successful run
    // into a configured-harness failure.
    let pane_exit = handle_request(
        &d,
        "run.pane_exited",
        json!({"card_id": card_id, "run_id": run_id}),
    )
    .unwrap_err();
    assert!(pane_exit.to_string().contains("no open run"), "{pane_exit}");
    let db = d.store.lock();
    let run = db.get_run(run_id).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Ok));
    assert!(run.ended_at.is_some());
    let card = db.get_card(card_id).unwrap().unwrap();
    assert_eq!(card.column_id, target_id);
    assert_eq!(card.status, CardStatus::Idle);
}

#[test]
fn run_done_rejects_queued_configured_runs_without_or_with_stale_run_id() {
    for stale in [false, true] {
        let mut config = Config::default();
        config.harness.insert(
            "custom".into(),
            HarnessDef {
                argv: vec!["custom-agent".into()],
                ..Default::default()
            },
        );
        let d = test_daemon(config);
        let (card_id, run_id) = {
            let db = d.store.lock();
            let card = db
                .create_card(&CardCreateParams {
                    title: "queued callback identity".into(),
                    harness: Some("custom".into()),
                    ..Default::default()
                })
                .unwrap();
            let run = db
                .enqueue_run_uow(&EnqueueRun {
                    card_id: card.id,
                    column_id: card.column_id,
                    harness: "custom",
                    argv_json: "[]",
                    prompt_snapshot: "p",
                    system_prompt_snapshot: None,
                    launch_spec_json: None,
                    session_id: None,
                    session: None,
                })
                .unwrap();
            (card.id, run.id)
        };

        let params = if stale {
            json!({"card_id": card_id, "run_id": run_id + 1, "outcome": "ok"})
        } else {
            json!({"card_id": card_id, "outcome": "ok"})
        };
        let err = handle_request(&d, "run.done", params).unwrap_err();
        if stale {
            assert!(
                err.to_string().contains("does not match active run"),
                "{err}"
            );
        } else {
            assert_eq!(
                err.to_string(),
                format!("invalid state: queued run for card {card_id} requires run_id")
            );
        }

        let db = d.store.lock();
        let run = db.get_run(run_id).unwrap();
        assert!(run.ended_at.is_none());
        assert!(run.outcome.is_none());
        assert_eq!(
            db.get_card(card_id).unwrap().unwrap().status,
            CardStatus::Queued
        );
    }
}

#[test]
fn reused_pane_done_maps_stale_run_identity_only_when_pane_matches() {
    let d = test_daemon(Config::default());
    let (card_id, stale_run_id, current_run_id) = add_reused_pane_runs(&d);

    let result = handle_request(
        &d,
        "run.done",
        json!({
            "card_id": card_id,
            "run_id": stale_run_id,
            "actor_pane_id": "w1:p-shared",
            "outcome": "ok"
        }),
    )
    .unwrap();
    assert_eq!(result["run"]["id"], current_run_id);
    assert_eq!(result["run"]["outcome"], "ok");
    assert_eq!(
        d.store.lock().get_run(stale_run_id).unwrap().outcome,
        Some(RunOutcome::Ok)
    );

    let other = test_daemon(Config::default());
    let (other_card_id, other_stale_run_id, other_current_run_id) = add_reused_pane_runs(&other);
    let denied = handle_request(
        &other,
        "run.done",
        json!({
            "card_id": other_card_id,
            "run_id": other_stale_run_id,
            "actor_pane_id": "w1:p-different",
            "outcome": "ok"
        }),
    )
    .unwrap_err();
    assert!(denied.to_string().contains("run"), "{denied}");
    assert!(other
        .store
        .lock()
        .get_run(other_current_run_id)
        .unwrap()
        .outcome
        .is_none());
}

#[test]
fn run_done_rejects_mismatching_run_id_for_a_different_active_replacement() {
    let mut config = Config::default();
    config.harness.insert(
        "custom".into(),
        HarnessDef {
            argv: vec!["custom-agent".into()],
            ..Default::default()
        },
    );
    let d = test_daemon(config);
    let (card_id, stale_run_id, active_run_id) = {
        let db = d.store.lock();
        let card = db
            .create_card(&CardCreateParams {
                title: "replacement callback identity".into(),
                harness: Some("custom".into()),
                ..Default::default()
            })
            .unwrap();
        let stale = db
            .enqueue_run_uow(&EnqueueRun {
                card_id: card.id,
                column_id: card.column_id,
                harness: "custom",
                argv_json: "[]",
                prompt_snapshot: "old",
                system_prompt_snapshot: None,
                launch_spec_json: None,
                session_id: None,
                session: None,
            })
            .unwrap();
        db.promote_run_uow(stale.id, Some("w1"), Some("old-pane"), None)
            .unwrap();
        db.finalize_run_uow(&FinalizeRun {
            run_id: stale.id,
            outcome: RunOutcome::Fail,
            summary: Some("replaced"),
            comments: &[],
            target_column_id: None,
            final_status: CardStatus::Failed,
            final_awaiting_reason: None,
            next: None,
        })
        .unwrap();

        let active = db
            .enqueue_run_uow(&EnqueueRun {
                card_id: card.id,
                column_id: card.column_id,
                harness: "custom",
                argv_json: "[]",
                prompt_snapshot: "new",
                system_prompt_snapshot: None,
                launch_spec_json: None,
                session_id: None,
                session: None,
            })
            .unwrap();
        db.promote_run_uow(active.id, Some("w1"), Some("new-pane"), None)
            .unwrap();
        (card.id, stale.id, active.id)
    };

    let err = handle_request(
        &d,
        "run.done",
        json!({
            "card_id": card_id,
            "run_id": stale_run_id,
            "outcome": "ok"
        }),
    )
    .unwrap_err();
    assert!(err.to_string().contains("run"), "{err}");

    let db = d.store.lock();
    assert_eq!(
        db.get_run(stale_run_id).unwrap().outcome,
        Some(RunOutcome::Fail)
    );
    assert!(db.get_run(active_run_id).unwrap().ended_at.is_none());
    assert_eq!(
        db.get_card(card_id).unwrap().unwrap().status,
        CardStatus::Running
    );
}

#[test]
fn run_done_rejects_queued_builtin_runs_before_pane_registration() {
    for harness in ["pi", "claude"] {
        let d = test_daemon(Config::default());
        let (card_id, run_id) = {
            let db = d.store.lock();
            let card = db
                .create_card(&CardCreateParams {
                    title: format!("queued builtin {harness}"),
                    harness: Some(harness.into()),
                    ..Default::default()
                })
                .unwrap();
            let run = db
                .enqueue_run_uow(&EnqueueRun {
                    card_id: card.id,
                    column_id: card.column_id,
                    harness,
                    argv_json: "[]",
                    prompt_snapshot: "p",
                    system_prompt_snapshot: None,
                    launch_spec_json: None,
                    session_id: None,
                    session: None,
                })
                .unwrap();
            (card.id, run.id)
        };

        let err = handle_request(
            &d,
            "run.done",
            json!({"card_id": card_id, "run_id": run_id, "outcome": "ok"}),
        )
        .unwrap_err();
        assert!(err.to_string().contains("no active run"), "{err}");

        let db = d.store.lock();
        let run = db.get_run(run_id).unwrap();
        assert!(run.ended_at.is_none());
        assert!(run.outcome.is_none());
        assert_eq!(
            db.get_card(card_id).unwrap().unwrap().status,
            CardStatus::Queued
        );
    }
}

#[test]
fn pane_exited_finalizes_matching_run_without_on_fail_transition() {
    let d = test_daemon(Config::default());
    let (card_id, run_id, source_id) = {
        let db = d.store.lock();
        let target = db
            .create_column(&ColumnCreateParams {
                name: "pane-exit target".into(),
                ..Default::default()
            })
            .unwrap();
        let source = db
            .create_column(&ColumnCreateParams {
                name: "pane-exit source".into(),
                trigger: Some(Trigger::Auto),
                on_fail_column_id: Some(target.id),
                ..Default::default()
            })
            .unwrap();
        let card = db
            .create_card(&CardCreateParams {
                title: "silent configured harness".into(),
                column_id: Some(source.id),
                ..Default::default()
            })
            .unwrap();
        let run = db
            .enqueue_run_uow(&EnqueueRun {
                card_id: card.id,
                column_id: source.id,
                harness: "fake",
                argv_json: "[]",
                prompt_snapshot: "silent",
                system_prompt_snapshot: None,
                launch_spec_json: None,
                session_id: None,
                session: None,
            })
            .unwrap();
        db.promote_run_uow(run.id, Some("w1"), Some("p1"), None)
            .unwrap();
        (card.id, run.id, source.id)
    };

    let stale = handle_request(
        &d,
        "run.pane_exited",
        json!({"card_id": card_id, "run_id": run_id + 1}),
    )
    .unwrap_err();
    assert!(stale.to_string().contains("run"));
    {
        let db = d.store.lock();
        assert!(db.get_run(run_id).unwrap().ended_at.is_none());
        let card = db.get_card(card_id).unwrap().unwrap();
        assert_eq!(card.status, CardStatus::Running);
        assert_eq!(card.column_id, source_id);
    }

    let res = handle_request(
        &d,
        "run.pane_exited",
        json!({"card_id": card_id, "run_id": run_id}),
    )
    .unwrap();
    assert_eq!(res["run"]["outcome"], "fail");
    assert_eq!(
        res["run"]["result_summary"],
        "configured harness exited without calling board done"
    );
    assert_eq!(res["card"]["status"], "failed");
    assert_eq!(res["card"]["column_id"], source_id);
    let detail = handle_request(&d, "card.get", json!({"id": card_id})).unwrap();
    assert!(detail["comments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|comment| comment["body"] == "pane exited without board done"));
}

#[test]
fn pane_exited_accepts_matching_queued_configured_run() {
    let d = test_daemon(Config::default());
    let (card_id, run_id, column_id) = {
        let db = d.store.lock();
        let column = db
            .create_column(&ColumnCreateParams {
                name: "queued configured".into(),
                on_fail_column_id: Some(db.default_column_id(BOARD_ID).unwrap()),
                ..Default::default()
            })
            .unwrap();
        let card = db
            .create_card(&CardCreateParams {
                title: "callback before registration".into(),
                column_id: Some(column.id),
                harness: Some("custom".into()),
                ..Default::default()
            })
            .unwrap();
        let run = db
            .enqueue_run_uow(&EnqueueRun {
                card_id: card.id,
                column_id: column.id,
                harness: "custom",
                argv_json: "[]",
                prompt_snapshot: "p",
                system_prompt_snapshot: None,
                launch_spec_json: None,
                session_id: None,
                session: None,
            })
            .unwrap();
        (card.id, run.id, column.id)
    };

    let result = handle_request(
        &d,
        "run.pane_exited",
        json!({"card_id": card_id, "run_id": run_id}),
    )
    .unwrap();

    assert_eq!(result["run"]["id"], run_id);
    assert_eq!(result["run"]["outcome"], "fail");
    assert_eq!(result["card"]["status"], "failed");
    assert_eq!(result["card"]["column_id"], column_id);
    let detail = handle_request(&d, "card.get", json!({"id": card_id})).unwrap();
    assert!(detail["comments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|comment| { comment["body"] == "pane exited without board done" }));
}

#[test]
fn pane_exited_rejects_builtin_runs_without_mutating_them() {
    for harness in ["pi", "claude"] {
        let d = test_daemon(Config::default());
        let (card_id, run_id) = {
            let db = d.store.lock();
            let card = db
                .create_card(&CardCreateParams {
                    title: format!("builtin {harness}"),
                    harness: Some(harness.into()),
                    ..Default::default()
                })
                .unwrap();
            let run = db
                .enqueue_run_uow(&EnqueueRun {
                    card_id: card.id,
                    column_id: card.column_id,
                    harness,
                    argv_json: "[]",
                    prompt_snapshot: "p",
                    system_prompt_snapshot: None,
                    launch_spec_json: None,
                    session_id: None,
                    session: None,
                })
                .unwrap();
            db.promote_run_uow(run.id, Some("w1"), Some("p1"), None)
                .unwrap();
            (card.id, run.id)
        };

        let err = handle_request(
            &d,
            "run.pane_exited",
            json!({"card_id": card_id, "run_id": run_id}),
        )
        .unwrap_err();
        assert!(err.to_string().contains("configured harness"), "{err}");

        let db = d.store.lock();
        let run = db.get_run(run_id).unwrap();
        assert!(run.ended_at.is_none());
        assert!(run.outcome.is_none());
        assert_eq!(
            db.get_card(card_id).unwrap().unwrap().status,
            CardStatus::Running
        );
        assert!(db.list_comments(card_id).unwrap().is_empty());
    }
}

#[test]
fn run_retry_rejects_every_kind_of_open_run_from_db_truth() {
    for (status, started) in [
        (CardStatus::Queued, false),
        (CardStatus::Blocked, true),
        (CardStatus::Awaiting, true),
    ] {
        let d = test_daemon(Config::default());
        let card_id = {
            let db = d.store.lock();
            let card = db
                .create_card(&CardCreateParams {
                    title: format!("{status:?}"),
                    ..Default::default()
                })
                .unwrap();
            let run = db
                .enqueue_run_uow(&EnqueueRun {
                    card_id: card.id,
                    column_id: card.column_id,
                    harness: "pi",
                    argv_json: "[]",
                    prompt_snapshot: "p",
                    system_prompt_snapshot: None,
                    launch_spec_json: None,
                    session_id: None,
                    session: None,
                })
                .unwrap();
            if started {
                db.promote_run_uow(run.id, Some("w1"), Some("p1"), None)
                    .unwrap();
            }
            if status == CardStatus::Awaiting {
                db.set_card_awaiting(card.id, AwaitingReason::IdleExpired)
                    .unwrap();
            } else {
                db.set_card_status(card.id, status).unwrap();
            }
            card.id
        };
        let err = handle_request(&d, "run.retry", json!({"card_id": card_id})).unwrap_err();
        assert_eq!(err.code(), 3);
        assert!(err.to_string().contains("open run"));
    }
}

#[test]
fn column_delete_rejects_queued_blocked_and_awaiting_open_runs() {
    for (status, started) in [
        (CardStatus::Queued, false),
        (CardStatus::Blocked, true),
        (CardStatus::Awaiting, true),
    ] {
        let d = test_daemon(Config::default());
        let (source_id, target_id) = {
            let db = d.store.lock();
            let target_id = db.default_column_id(BOARD_ID).unwrap();
            let source = db
                .create_column(&ColumnCreateParams {
                    name: "Source".into(),
                    ..Default::default()
                })
                .unwrap();
            let card = db
                .create_card(&CardCreateParams {
                    title: format!("{status:?}"),
                    column_id: Some(source.id),
                    ..Default::default()
                })
                .unwrap();
            let run = db
                .enqueue_run_uow(&EnqueueRun {
                    card_id: card.id,
                    column_id: source.id,
                    harness: "pi",
                    argv_json: "[]",
                    prompt_snapshot: "p",
                    system_prompt_snapshot: None,
                    launch_spec_json: None,
                    session_id: None,
                    session: None,
                })
                .unwrap();
            if started {
                db.promote_run_uow(run.id, Some("w1"), Some("p1"), None)
                    .unwrap();
            }
            if status == CardStatus::Awaiting {
                db.set_card_awaiting(card.id, AwaitingReason::AgentDone)
                    .unwrap();
            } else {
                db.set_card_status(card.id, status).unwrap();
            }
            (source.id, target_id)
        };

        let err = handle_request(
            &d,
            "column.delete",
            json!({"id": source_id, "move_cards_to": target_id}),
        )
        .unwrap_err();
        assert_eq!(err.code(), 3);
        assert!(err.to_string().contains("open run"));
    }
}
