//! Native-only bidirectional peer session federation frames over an existing host bridge.
//! Excluded from the WebView protocol surface; routed exclusively by native clients.
use crate::{
    CachedSessionSnapshot, PeerHostInfo, PeerSessionCaller, PeerWatchMode, SessionLiveStatus,
    SessionOverview, SessionSearchHit, SessionSendOutcome, SessionSummaryItem, SessionTurnDetail,
    SessionWatchOutcome,
};
use serde::{Deserialize, Serialize};

/// Maximum concurrent reverse peer queries handled per host bridge.
pub const MAX_IN_FLIGHT_QUERIES: usize = 4;

/// Control messages sent from a native client to mark a connection as a peer hub bridge.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "peer_control", rename_all = "snake_case")]
pub enum Request {
    RegisterPeerBridge { host_id: String, host_name: String },
}

/// Control acknowledgements for native peer bridge registration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "peer_control", rename_all = "snake_case")]
pub enum Response {
    PeerBridgeRegistered,
    Error { code: String, message: String },
}

/// Read-only cross-host session query initiated by an execution host's daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Query {
    Hosts,
    List {
        #[serde(default)]
        host_id: Option<String>,
        #[serde(default)]
        query: Option<String>,
        limit: u32,
        #[serde(default)]
        include_archived: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_ids: Option<Vec<String>>,
    },
    Search {
        #[serde(default)]
        host_id: Option<String>,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_ids: Option<Vec<String>>,
        query: String,
        limit: u32,
    },
    Overview {
        host_id: String,
        session_id: String,
        #[serde(default)]
        turn_offset: Option<u32>,
        #[serde(default)]
        turn_limit: Option<u32>,
    },
    Turn {
        host_id: String,
        session_id: String,
        turn_index: u32,
    },
    Snapshot {
        host_id: String,
        session_id: String,
    },
    Status {
        host_id: String,
        session_id: String,
    },
    DeliverNotice {
        host_id: String,
        session_id: String,
        caller: PeerSessionCaller,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice_id: Option<String>,
    },
    DeliverMessage {
        host_id: String,
        session_id: String,
        request_id: String,
        caller: PeerSessionCaller,
        text: String,
    },
    Watch {
        host_id: String,
        session_id: String,
        caller: PeerSessionCaller,
        mode: PeerWatchMode,
        #[serde(default)]
        note: Option<String>,
    },
}

/// Read-only response returned from the native peer hub back to the requesting host daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QueryResult {
    Hosts {
        hosts: Vec<PeerHostInfo>,
    },
    Sessions {
        sessions: Vec<SessionSummaryItem>,
        #[serde(default)]
        warnings: Vec<String>,
    },
    Search {
        hits: Vec<SessionSearchHit>,
        #[serde(default)]
        warnings: Vec<String>,
    },
    Overview {
        overview: Box<SessionOverview>,
    },
    Turn {
        turn: Box<SessionTurnDetail>,
    },
    Snapshot {
        snapshot: Box<CachedSessionSnapshot>,
    },
    Status {
        status: Box<SessionLiveStatus>,
    },
    Delivered {
        outcome: Box<SessionSendOutcome>,
    },
    Watched {
        outcome: Box<SessionWatchOutcome>,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Reverse frame emitted on a registered bridge's stdout from daemon to hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRequest {
    pub peer_request_id: String,
    pub query: Query,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_offset_ms: Option<u64>,
}

/// Reverse reply emitted on a registered bridge's stdin from hub to daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireReply {
    pub peer_reply_id: String,
    pub result: QueryResult,
}
