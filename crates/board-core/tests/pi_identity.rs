use board_core::db::{Db, EnqueueRun, FinalizeRun, ManagedPiIdentity, ManagedPiMismatch};
use board_core::protocol::{CardCreateParams, CardStatus, RunOutcome};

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
fn binding_and_mismatch_survive_reopen() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path();
    let (card_id, expected) = {
        let db = Db::open(path).unwrap();
        let (card_id, identity) = queue(&db, "pi", true);
        assert!(!db.bind_managed_pi_identity(&identity).unwrap());
        promote(&db, &identity);
        (card_id, identity)
    };
    let db = Db::open(path).unwrap();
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
    assert!(comments[0]
        .body
        .contains("Managed Pi process mismatch (gone)"));
}

#[test]
fn v15_to_v16_adds_only_the_identity_table_and_preserves_existing_bytes() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let read_rows = |conn: &rusqlite::Connection| {
        conn.query_row("SELECT CAST(cards.title AS BLOB), CAST(runs.prompt_snapshot AS BLOB), CAST(comments.body AS BLOB)
                        FROM cards JOIN runs ON runs.card_id=cards.id JOIN comments ON comments.card_id=cards.id",
            [], |row| Ok((row.get::<_,Vec<u8>>(0)?, row.get::<_,Vec<u8>>(1)?, row.get::<_,Vec<u8>>(2)?))).unwrap()
    };
    let before = {
        let conn = rusqlite::Connection::open(tmp.path()).unwrap();
        // Exact schema.sql from c57bf963, before the managed-Pi addition.
        conn.execute_batch(include_str!("fixtures/schema-v15.sql"))
            .unwrap();
        conn.execute_batch("PRAGMA user_version=15;
            INSERT INTO projects(id) VALUES (1);
            INSERT INTO boards(id,project_id,name) VALUES (1,1,'global');
            INSERT INTO columns(id,board_id,name,position) VALUES (1,1,'Todo',0);
            INSERT INTO cards(id,board_id,column_id,position,title) VALUES (1,1,1,0,'已有 card ');
            INSERT INTO runs(id,card_id,column_id,harness,argv_json,prompt_snapshot) VALUES (1,1,1,'pi','[]','已有 prompt ');
            INSERT INTO comments(card_id,author,body) VALUES (1,'system','已有 comment ');").unwrap();
        read_rows(&conn)
    };
    let db = Db::open(tmp.path()).unwrap();
    assert_eq!(db.user_version().unwrap(), 16);
    assert_eq!(db.managed_pi_identity(1).unwrap(), None);
    let conn = rusqlite::Connection::open(tmp.path()).unwrap();
    assert_eq!(read_rows(&conn), before);
    assert_eq!(
        conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        0
    );
}

#[test]
fn inherited_report_rechecks_source_before_binding_new_run() {
    for stale in [false, true] {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let db = Db::open(tmp.path()).unwrap();
        let (card_id, source) = queue(&db, "pi", true);
        promote(&db, &source);
        assert!(db.bind_managed_pi_identity(&source).unwrap());
        if stale {
            assert_eq!(
                db.mark_managed_pi_mismatch(&source, ManagedPiMismatch::Gone)
                    .unwrap(),
                Some(card_id)
            );
        }
        let column_id = db.require_card(card_id).unwrap().column_id;
        let next = db
            .finalize_run_uow(&FinalizeRun {
                run_id: source.run_id,
                outcome: RunOutcome::Ok,
                summary: None,
                comments: &[],
                target_column_id: None,
                final_status: CardStatus::Queued,
                final_awaiting_reason: None,
                next: Some(EnqueueRun {
                    card_id,
                    column_id,
                    harness: "pi",
                    argv_json: "[]",
                    prompt_snapshot: "fixture",
                    system_prompt_snapshot: Some("managed"),
                    launch_spec_json: None,
                    session_id: None,
                    session: None,
                }),
            })
            .unwrap()
            .next_run
            .unwrap();
        let verified = ManagedPiIdentity {
            run_id: next.id,
            ..source.clone()
        };
        promote(&db, &verified);
        assert_eq!(
            db.inherit_managed_pi_identity(source.run_id, &verified)
                .unwrap(),
            !stale
        );
        assert_eq!(
            db.managed_pi_identity(next.id).unwrap(),
            (!stale).then_some(verified)
        );
    }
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
