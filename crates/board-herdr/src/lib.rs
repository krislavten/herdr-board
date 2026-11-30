//! board-herdr — a typed, blocking client for the herdr socket API.
//!
//! herdr speaks NDJSON over a unix socket (`~/.config/herdr/herdr.sock`, or
//! `$HERDR_SOCKET`). Each request is one line
//! `{"id","method","params"}` and each reply is one line
//! `{"id","result"}` or `{"id","error":{code,message}}`.
//!
//! Two connection types:
//! - [`HerdrClient`] — request/response (workspace/tab/agent/pane/
//!   notification/session calls). Blocking; wrap in `spawn_blocking` in async
//!   code.
//! - [`HerdrEvents`] — a separate persistent connection streaming
//!   [`HerdrEvent`]s via `events.subscribe`.
//!
//! Method and field names are verified against `herdr api schema --json`
//! (Herdr 0.9.0, protocol 22), captured in `docs/herdr-0.9.0-schema.json`
//! (legacy fixture at `tests/fixtures/schema.json` is protocol 20).

mod client;
mod envelope;
mod error;
mod events;
mod params;
mod transport;
mod types;

/// The Herdr release this client's schema fixture was captured from.
pub const SUPPORTED_HERDR_VERSION: &str = "0.9.0";
/// Every Herdr release accepted by the gate. Each entry was verified against
/// `herdr api schema --json`: 0.9.1 serves protocol 22 and differs from 0.9.0
/// only by one added method (`pane.link.resolve`) and its result type.
/// 0.9.5 (2026-11-30, local): protocol 22; vs 0.9.0 removes only the unused
/// `pane.graphics.*` methods and adds `pane.clear` / `server.ssh_agent.register`.
pub const SUPPORTED_HERDR_VERSIONS: &[&str] = &[SUPPORTED_HERDR_VERSION, "0.9.1", "0.9.5"];
/// The only Herdr socket protocol supported by this client.
pub const SUPPORTED_HERDR_PROTOCOL: u32 = 22;

pub use client::HerdrClient;
pub use envelope::{ErrorBody, Request, Response};
pub use error::{HerdrError, Result};
pub use events::{
    parse_event_line, watch_subscriptions, Backoff, HerdrEvent, HerdrEvents, Subscription,
};
pub use params::{
    AgentPromptParams, AgentPromptWaitOptions, AgentStartParams, AgentWaitParams, PaneRenameParams,
    PaneSplitParams, TabCreateParams, TabRenameParams, WorkspaceCreateParams,
};
pub use transport::{default_socket_path, SocketDeadlines};
pub use types::{
    AgentInfo, AgentSession, AgentStarted, AgentStatus, Layout, LayoutPane, LayoutSplit,
    NotificationShown, NotificationSound, PaneInfo, PaneReadResult, Pong, ReadSource, Rect,
    SessionSnapshot, SplitDirection, TabCreated, TabInfo, WorkspaceCreated, WorkspaceInfo,
};
