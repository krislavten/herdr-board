//! Durable managed Pi identity evidence, separate from the run lifecycle.

use rusqlite::{params, OptionalExtension};

use super::Db;
use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPiIdentity {
    pub run_id: i64,
    pub herdr_socket: String,
    pub pane_id: String,
    pub terminal_id: String,
    pub pid: u32,
    pub generation: String,
    pub mismatch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedPiMismatch {
    Gone,
    Replaced,
}

impl ManagedPiMismatch {
    fn as_str(self) -> &'static str {
        match self {
            Self::Gone => "gone",
            Self::Replaced => "replaced",
        }
    }
}

impl Db {
    pub fn managed_pi_identity(&self, run_id: i64) -> Result<Option<ManagedPiIdentity>> {
        Ok(self
            .conn
            .query_row(
                "SELECT herdr_socket,pane_id,terminal_id,pid,generation,mismatch
             FROM managed_pi_identity WHERE run_id=?1",
                [run_id],
                |r| {
                    Ok(ManagedPiIdentity {
                        run_id,
                        herdr_socket: r.get(0)?,
                        pane_id: r.get(1)?,
                        terminal_id: r.get(2)?,
                        pid: r.get(3)?,
                        generation: r.get(4)?,
                        mismatch: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Insert the first report only after the exact pane has been promoted for
    /// a live managed Pi run. A different process may not reset the baseline.
    /// The caller must already have verified the socket and terminal identity.
    pub fn bind_managed_pi_identity(&self, identity: &ManagedPiIdentity) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT INTO managed_pi_identity(run_id,herdr_socket,pane_id,terminal_id,pid,generation)
             SELECT id,?2,?3,?4,?5,?6 FROM runs
             WHERE id=?1 AND herdr_pane_id=?3 AND harness='pi' AND system_prompt_snapshot IS NOT NULL
               AND started_at IS NOT NULL AND ended_at IS NULL
             ON CONFLICT(run_id) DO NOTHING",
            params![identity.run_id, identity.herdr_socket, identity.pane_id, identity.terminal_id,
                identity.pid, identity.generation],
        )?;
        Ok(n == 1)
    }

    /// Transfer only the unchanged, still-unflagged source for this card, with
    /// the exact tuple the spawner verified. The SELECT and INSERT are atomic.
    pub fn inherit_managed_pi_identity(
        &self,
        source: i64,
        verified: &ManagedPiIdentity,
    ) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT INTO managed_pi_identity(run_id,herdr_socket,pane_id,terminal_id,pid,generation)
             SELECT target.id,i.herdr_socket,i.pane_id,i.terminal_id,i.pid,i.generation
             FROM managed_pi_identity i JOIN runs origin ON origin.id=i.run_id
             JOIN runs target ON target.id=?1 AND target.card_id=origin.card_id
             WHERE i.run_id=?7 AND i.mismatch IS NULL AND origin.ended_at IS NOT NULL
               AND i.herdr_socket=?2 AND i.pane_id=?3 AND i.terminal_id=?4 AND i.pid=?5 AND i.generation=?6
               AND origin.herdr_pane_id=i.pane_id AND target.herdr_pane_id=i.pane_id
               AND origin.harness='pi' AND target.harness='pi' AND target.system_prompt_snapshot IS NOT NULL
               AND target.started_at IS NOT NULL AND target.ended_at IS NULL
             ON CONFLICT(run_id) DO NOTHING",
            params![verified.run_id, verified.herdr_socket, verified.pane_id, verified.terminal_id,
                verified.pid, verified.generation, source],
        )?;
        Ok(n == 1)
    }

    /// Durable marker and visible card comment commit together, once per run.
    /// A late sample for a completed run (or other binding) has no effects.
    /// Returns the card id only when a new marker has been committed.
    pub fn mark_managed_pi_mismatch(
        &self,
        expected: &ManagedPiIdentity,
        reason: ManagedPiMismatch,
    ) -> Result<Option<i64>> {
        let tx = self.conn.unchecked_transaction()?;
        let card_id = tx
            .query_row(
                "UPDATE managed_pi_identity SET mismatch=?7
             WHERE run_id=?1 AND herdr_socket=?2 AND pane_id=?3 AND terminal_id=?4
               AND pid=?5 AND generation=?6 AND mismatch IS NULL
               AND EXISTS(SELECT 1 FROM runs WHERE id=?1 AND herdr_pane_id=?3 AND ended_at IS NULL)
             RETURNING (SELECT card_id FROM runs WHERE id=?1)",
                params![
                    expected.run_id,
                    expected.herdr_socket,
                    expected.pane_id,
                    expected.terminal_id,
                    expected.pid,
                    expected.generation,
                    reason.as_str()
                ],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        if let Some(card_id) = card_id {
            tx.execute(
                "INSERT INTO comments(card_id,author,body) VALUES (?1,'system',?2)",
                params![card_id, format!(
                    "Managed Pi process mismatch ({}): run {}, pane {}, registered PID {}. Run left open for review.",
                    reason.as_str(), expected.run_id, expected.pane_id, expected.pid)],
            )?;
        }
        tx.commit()?;
        Ok(card_id)
    }
}
