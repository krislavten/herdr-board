use board_core::db::{Db, EnqueueRun, ManagedPiIdentity, ManagedPiMismatch};
use board_core::protocol::{CardCreateParams, CardStatus};

fn queue(db: &Db, harness: &str, managed: bool) -> (i64, ManagedPiIdentity) {
    let card = db
        .create_card(&CardCreateParams {
            title: "fixture".into(),
            ..Default::default()
        })
        .unwrap();
    let run = db
        .enqueue_run_uow(&EnqueueRun {
            card_id: card.id,
            column_id: card.column_id,
            harness,
            argv_json: "[]",
            prompt_snapshot: "fixture",
            system_prompt_snapshot: managed.then_some("managed fixture"),
            launch_spec_json: None,
            session_id: None,
            session: None,
        })
        .unwrap();
    (
        card.id,
        ManagedPiIdentity {
            run_id: run.id,
            herdr_socket: "/tmp/isolated.sock".into(),
            pane_id: "w1:p3".into(),
            terminal_id: "terminal-1".into(),
            pid: 42,
            generation: "fixture-start".into(),
            mismatch: None,
        },
    )
}

fn promote(db: &Db, identity: &ManagedPiIdentity) {
    db.promote_run_uow(identity.run_id, Some("w1"), Some(&identity.pane_id), None)
        .unwrap();
}

#[test]
fn migration_preserves_the_first_binding_and_mismatch_across_reopen() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path();
    let (card_id, expected) = {
        let db = Db::open(path).unwrap();
        let (card_id, identity) = queue(&db, "pi", true);
        assert!(!db.bind_managed_pi_identity(&identity).unwrap());
        promote(&db, &identity);
        (card_id, identity)
    };
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch("DROP TABLE managed_pi_identity; PRAGMA user_version=15;")
        .unwrap();
    let db = Db::open(path).unwrap();
    assert_eq!(db.user_version().unwrap(), 16);
    assert!(db.bind_managed_pi_identity(&expected).unwrap());
    let intruder = ManagedPiIdentity {
        pid: 43,
        ..expected.clone()
    };
    assert!(!db.bind_managed_pi_identity(&intruder).unwrap());
    drop(db);

    let db = Db::open(path).unwrap();
    assert_eq!(
        db.managed_pi_identity(expected.run_id).unwrap(),
        Some(expected.clone())
    );
    assert_eq!(
        db.mark_managed_pi_mismatch(&intruder, ManagedPiMismatch::Gone)
            .unwrap(),
        None
    );
    assert_eq!(
        db.mark_managed_pi_mismatch(&expected, ManagedPiMismatch::Gone)
            .unwrap(),
        Some(card_id)
    );
    assert_eq!(
        db.mark_managed_pi_mismatch(&expected, ManagedPiMismatch::Gone)
            .unwrap(),
        None
    );
    assert_eq!(db.get_run(expected.run_id).unwrap().ended_at, None);
    assert_eq!(
        db.require_card(card_id).unwrap().status,
        CardStatus::Running
    );
    drop(db);

    let db = Db::open(path).unwrap();
    assert_eq!(
        db.managed_pi_identity(expected.run_id)
            .unwrap()
            .unwrap()
            .mismatch
            .as_deref(),
        Some("gone")
    );
    let comments = db.list_comments(card_id).unwrap();
    assert_eq!(comments.len(), 1);
    assert!(
        comments[0]
            .body
            .contains("Managed Pi process mismatch (gone)")
    );
}

#[test]
fn no_report_binds_to_a_legacy_other_harness_or_wrong_pane() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let db = Db::open(tmp.path()).unwrap();
    for (harness, managed) in [("claude", true), ("pi", false)] {
        let (_, identity) = queue(&db, harness, managed);
        promote(&db, &identity);
        assert!(!db.bind_managed_pi_identity(&identity).unwrap());
        assert_eq!(db.managed_pi_identity(identity.run_id).unwrap(), None);
    }
    let (_, mut identity) = queue(&db, "pi", true);
    promote(&db, &identity);
    identity.pane_id = "w1:p4".into();
    assert!(!db.bind_managed_pi_identity(&identity).unwrap());
}
