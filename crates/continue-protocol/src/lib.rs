//! Versioned, agent-independent desktop/host wire contract.
pub mod lifecycle;
pub mod peer;
pub mod timeout;
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use timeout::{RpcTier, TimeoutPolicy, TimeoutProfile, rpc_tier, rpc_tier_for_method};
use ts_rs::TS;

pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 2 * 1024 * 1024;

/// Selectable native backend variants of one displayed model.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModelVariant {
    /// Native selectable ID; travels through existing model persistence and queue identity.
    pub model: String,
    pub label: String,
    pub context_window: Option<f64>,
}
/// Syntax of native absolute paths on the execution host, not the UI platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PathSyntax {
    Posix,
    Windows,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
}
/// Ephemeral PTY owned by the host daemon; never restored after daemon restart.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TerminalInfo {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub exited: bool,
    pub exit_code: Option<u32>,
    /// Canonical working directory of this terminal shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cwd: Option<String>,
    /// Present when a foreground process group other than the login shell owns the PTY.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub foreground_busy: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    Running,
    Waiting,
    Completed,
    Failed,
    Stopped,
    Unknown,
}
impl Status {
    pub fn active(&self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub agent: String,
    pub native_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Session-locked Provider source selected when the conversation is created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub provider_selection: Option<ProviderSelection>,
    /// Display name of the locked App Provider captured for UI and offline diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub provider_name: Option<String>,
    pub status: Status,
    pub created_at: f64,
    #[serde(default)]
    pub custom_title: bool,
    /// The native title-generation request was already sent for this session.
    #[serde(default)]
    pub title_requested: bool,
    #[serde(default)]
    pub pinned_at: Option<f64>,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub archived: bool,
    /// Parent session ID when this session is a side chat; live server projection only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent_session_id: Option<String>,
    /// Highest-priority active side-chat status (`running` or `waiting`) for a parent session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub side_chat_status: Option<Status>,
    /// Live server projection only; absent on older servers and in durable history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_session_open: Option<bool>,
    /// Active turn, pending approval or background work; live evidence only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_session_busy: Option<bool>,
    /// Latest side write operation (turn or native launch) awaiting confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub side_write_pending: Option<String>,
    /// ID of the native close which still needs host-side verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_close_pending: Option<String>,
    /// Close acknowledgement carried only on a side-write confirmation response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_closed_by_confirmation: Option<bool>,
    /// Elapsed inactivity duration in milliseconds computed on the host clock; live server projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub idle_ms: Option<f64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}
/// Stable keyset cursor for history across all visible projects on one host.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RecentCursor {
    pub updated_at: f64,
    pub id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RecentSession {
    pub session: Session,
    pub updated_at: f64,
}
/// Connected or configured host visible to cross-host session discovery.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PeerHostInfo {
    pub host_id: String,
    pub host_name: String,
    pub connected: bool,
    pub is_self: bool,
}
/// Host-qualified conversation summary for `@` completion and CLI listing.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSummaryItem {
    pub host_id: String,
    pub host_name: String,
    pub project_id: String,
    pub project_name: String,
    pub project_path: String,
    pub session_id: String,
    pub title: String,
    pub agent: String,
    pub status: Status,
    pub updated_at: f64,
    pub created_at: f64,
    #[serde(default)]
    pub archived: bool,
}
/// Compact per-turn digest with user prompt, assistant reply, and activity counts.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionTurnDigest {
    pub turn_index: u32,
    pub request_id: String,
    pub at: f64,
    pub user_text: String,
    pub assistant_text: String,
    pub tool_count: u32,
    pub changed_files: u32,
    pub subagent_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub status: Option<Status>,
}
/// Bounded, redacted summary of one tool call inside a conversation turn.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionToolDigest {
    pub id: String,
    pub name: String,
    pub input_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub output_summary: Option<String>,
    pub is_error: bool,
}
/// Paginated overview of a conversation across local or SSH hosts.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionOverview {
    pub meta: SessionSummaryItem,
    pub total_turns: u32,
    pub turns: Vec<SessionTurnDigest>,
    pub subagents: Vec<Subagent>,
    #[serde(default)]
    pub cached_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snapshot_at: Option<f64>,
}
/// Detailed inspection of a single turn including tools, file changes, and subagents.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionTurnDetail {
    pub meta: SessionSummaryItem,
    pub turn_index: u32,
    pub total_turns: u32,
    pub request_id: String,
    pub at: f64,
    pub user_text: String,
    pub assistant_text: String,
    pub tools: Vec<SessionToolDigest>,
    pub changed_files: Vec<TaskChange>,
    pub subagents: Vec<Subagent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub status: Option<Status>,
    #[serde(default)]
    pub cached_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snapshot_at: Option<f64>,
}
/// Keyword match across conversation titles, turns, tool summaries, or changed paths.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSearchHit {
    pub meta: SessionSummaryItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn_index: Option<u32>,
    pub match_kind: String,
    pub snippet: String,
    #[serde(default)]
    pub cached_fallback: bool,
}
/// Redacted, bounded conversation snapshot staged onto an execution host for offline fallback.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CachedSessionSnapshot {
    pub meta: SessionSummaryItem,
    pub turns: Vec<SessionTurnDetail>,
    pub subagents: Vec<Subagent>,
    pub captured_at: f64,
}
/// Live execution, queue, and blocking-prompt status of a conversation.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionLiveStatus {
    pub meta: SessionSummaryItem,
    pub agent_session_open: bool,
    pub agent_session_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub phase: Option<ExecutionPhase>,
    pub queued_messages: u32,
    pub queue_paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub queue_pause_reason: Option<String>,
    pub pending_approval: bool,
    pub pending_question: bool,
    pub active_subagents: u32,
    pub active_background_tasks: u32,
    pub total_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_assistant_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub status_message: Option<String>,
}
/// Provenance identity of a calling session for authorized cross-session interactions.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PeerSessionCaller {
    pub host_id: String,
    pub host_name: String,
    pub session_id: String,
    pub title: String,
    pub hop: u32,
}
/// How an inter-session message or event was delivered on the target host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PeerDeliveryKind {
    Started,
    Queued,
    Notice,
    DowngradedToNotice,
}
/// Outcome of delivering a message or notice to another conversation.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSendOutcome {
    pub target_host_id: String,
    pub target_session_id: String,
    pub target_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub request_id: Option<String>,
    pub delivery: PeerDeliveryKind,
    pub hop: u32,
    pub message: String,
}
/// Completion callback delivery mode for `latte-continue watch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PeerWatchMode {
    Notice,
    Wake,
}
/// Outcome of registering a one-shot turn-completion watcher on another conversation.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionWatchOutcome {
    pub watcher_id: String,
    pub target_host_id: String,
    pub target_session_id: String,
    pub target_title: String,
    pub mode: PeerWatchMode,
    pub already_settled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub settled_status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub queued_messages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub queue_paused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub queue_pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub summary: Option<String>,
}
/// Minimal incremental projection for sessions whose static metadata (`title`, `agent`,
/// `model`, `created_at`) has not changed since the client's watermark.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionStatePatch {
    pub id: String,
    pub project_id: String,
    pub status: Status,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pinned_at: Option<f64>,
    pub updated_at: f64,
    #[ts(type = "number")]
    pub last_event_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub unread_seq: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub background_unread_seq: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub native_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub side_chat_status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_session_open: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_session_busy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub side_write_pending: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_close_pending: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub idle_ms: Option<f64>,
}
/// Full session snapshot paired with its latest activity watermark for incremental upserts.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionStateUpsert {
    pub session: Session,
    pub updated_at: f64,
    #[ts(type = "number")]
    pub last_event_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub unread_seq: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub background_unread_seq: Option<f64>,
}
impl Effort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}
/// Presentation-only execution phase; never contains reasoning text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    Waiting,
    Thinking,
    Replying,
}

/// Latest main-agent request input, never cumulative billing usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ContextUsage {
    pub model: String,
    pub used_tokens: f64,
    pub window_tokens: Option<f64>,
}
/// Main-agent totals for a single submitted turn. Missing telemetry stays unknown.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TurnUsage {
    pub input_tokens: Option<f64>,
    pub cache_read_tokens: Option<f64>,
    pub cache_write_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub model_time_ms: Option<f64>,
    pub steps: Option<f64>,
}
/// Native child execution evidence, separate from the main turn's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Running,
    Paused,
    Completed,
    Failed,
    Stopped,
    Unknown,
}
impl SubagentStatus {
    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SubagentUpdate {
    pub id: String,
    pub tool_use_id: Option<String>,
    pub title: Option<String>,
    /// Native agent role, when explicitly reported by the adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_type: Option<String>,
    pub status: Option<SubagentStatus>,
    pub summary: Option<String>,
    pub last_tool: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Subagent {
    pub id: String,
    pub native_id: String,
    pub tool_use_id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_type: Option<String>,
    pub status: SubagentStatus,
    pub summary: Option<String>,
    pub last_tool: Option<String>,
    pub started_at: Option<f64>,
    pub updated_at: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BackgroundTaskUpdate {
    pub id: String,
    pub tool_use_id: Option<String>,
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub command: Option<String>,
    pub status: Option<SubagentStatus>,
    pub summary: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BackgroundTask {
    pub id: String,
    pub native_id: String,
    pub tool_use_id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub command: Option<String>,
    pub status: SubagentStatus,
    pub summary: Option<String>,
    pub started_at: Option<f64>,
    pub updated_at: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    TurnChanges {
        changes: TurnChanges,
    },
    Subagent {
        update: SubagentUpdate,
    },
    Progress {
        phase: ExecutionPhase,
    },
    Usage {
        context: Option<ContextUsage>,
        totals: Option<TurnUsage>,
    },
    User {
        text: String,
        request_id: String,
    },
    /// Persisted native-input handoff; does not claim execution has started.
    QueuedMessageSent {
        text: String,
        request_id: String,
    },
    Text {
        text: String,
    },
    Tool {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        content: Value,
        is_error: bool,
    },
    Question {
        request_id: String,
        tool_use_id: Option<String>,
        questions: Vec<UserQuestion>,
    },
    QuestionResolved {
        request_id: String,
        answers: Option<Vec<QuestionAnswer>>,
    },
    Approval {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        tool_use_id: Option<String>,
        tool: String,
        input: Value,
    },
    ApprovalResolved {
        request_id: String,
        allow: bool,
    },
    State {
        status: Status,
        message: Option<String>,
    },
    Notice {
        text: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Event {
    pub seq: f64,
    pub session_id: String,
    pub at: f64,
    pub event: EventKind,
    /// Present when `event` carries a size-bounded preview: byte length of the
    /// full payload, loadable as streamable chunks via `Request::EventContent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub content_size: Option<usize>,
}
/// How an `EventContent` chunk encodes the full payload: text streams the raw
/// payload for progressive display; json must be parsed once fully received.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ContentEncoding {
    Text,
    Json,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub directory: bool,
}
/// Adapter-owned native permission choice; IDs are never translated by the UI.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentPermissionMode {
    pub id: String,
    pub label: String,
    pub description: String,
    pub elevated: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub provider_protocols: Vec<ProviderProtocol>,
    pub detail: String,
}
/// Explicit Provider source choice for pre-session catalog queries or session creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ProviderSelection {
    Cli,
    Provider { provider_id: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProtocol {
    AnthropicMessages,
    OpenaiChat,
    OpenaiResponses,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuth {
    None,
    Bearer,
    ApiKey,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub model_labels: std::collections::BTreeMap<String, String>,
    /// Provider-declared base model IDs that support Claude Code's 1M mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models_1m: Vec<String>,
    pub auth: ProviderAuth,
    pub has_credential: bool,
    #[serde(default)]
    pub revision: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderTarget {
    pub ssh: String,
    pub server_path: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentProviderBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host_id: Option<String>,
    pub agent: String,
    pub provider_id: String,
    pub provider_revision: String,
}
// Only used by native clients and host services over private transport; never a UI response.
#[derive(Clone, Serialize, Deserialize, TS)]
pub struct ProviderSnapshot {
    pub provider: Provider,
    pub credential: String,
}
impl std::fmt::Debug for ProviderSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderSnapshot")
            .field("provider", &self.provider)
            .field("credential", &"[redacted]")
            .finish()
    }
}
/// An explicit per-turn override, independent of the receiving host's saved bindings.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AgentEnvironment(pub std::collections::BTreeMap<String, String>);
impl AgentEnvironment {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl std::fmt::Debug for AgentEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentEnvironment")
            .field("names", &self.0.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "snapshot", rename_all = "snake_case")]
pub enum TurnProvider {
    Cli,
    Snapshot(Box<ProviderSnapshot>),
    /// App-owned launch settings, transported privately and never persisted by the host.
    Configured {
        provider: Option<Box<ProviderSnapshot>>,
        environment: AgentEnvironment,
    },
    /// Ephemeral connection-scoped digest referencing a `TurnProvider` registered earlier on the same connection.
    Cached {
        digest: String,
    },
}
#[derive(Clone, Serialize, Deserialize, TS)]
pub struct ProviderDraft {
    pub id: Option<String>,
    pub name: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub model_labels: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models_1m: Vec<String>,
    pub auth: ProviderAuth,
    /// None preserves a saved credential; plaintext is write-only over the private host transport.
    pub credential: Option<String>,
}
impl std::fmt::Debug for ProviderDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderDraft")
            .field("id", &self.id)
            .field("credential", &"[redacted]")
            .finish_non_exhaustive()
    }
}
/// Current installed skill metadata, read on the execution host without invoking it.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub directory: String,
}
/// Host-local skill installations. Platform skills are scoped to Work launches.
/// One selected file, already uploaded to this host's private attachment store.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SkillImportFile {
    pub path: String,
    pub attachment: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    Platform,
    System,
    /// Legacy wire value; global skill management rejects project scope.
    Project,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillState {
    Enabled,
    Disabled,
    Uninstalled,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ManagedSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub scope: SkillScope,
    pub state: SkillState,
    pub directory: Option<String>,
    pub origin: String,
}
/// A command reported by the selected native Agent in the project context.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct QueuedMessage {
    pub request_id: String,
    pub text: String,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub permission_mode: Option<String>,
    pub revision: u32,
    pub created_at: f64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentCommandKind {
    Command,
    Skill,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentSlashCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub description: String,
    pub argument_hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kind: Option<AgentCommandKind>,
    /// Presentation hint supplied only for an advertised native command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub ui_action: Option<AgentCommandUiAction>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentCommandUiAction {
    Subagents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ComposerPredictionStatus {
    Pending,
    Ready,
    None,
    Unsupported,
    Failed,
}

/// Optional memory-only projection carried by the ordinary session read.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ComposerPredictionSnapshot {
    pub status: ComposerPredictionStatus,
    pub source_request_id: Option<String>,
    /// Sequence of the durable source User event, independent of history windows.
    pub source_user_seq: Option<f64>,
    pub generation_id: Option<String>,
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Request {
    Hello {
        version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        timeout_profile: Option<TimeoutProfile>,
    },
    /// Read an existing memory-only prediction; never starts inference.
    ComposerPrediction {
        session_id: String,
    },
    Projects,
    Terminals {
        project_id: String,
    },
    CreateTerminal {
        project_id: String,
        terminal_id: String,
        cols: u16,
        rows: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        repo_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        cwd: Option<String>,
    },
    /// Resolve canonical project root and active Agent working directory for terminal navigation.
    TerminalWorkdir {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        repo_path: Option<String>,
    },
    ReadTerminal {
        terminal_id: String,
        after: f64,
    },
    WriteTerminal {
        terminal_id: String,
        data: Vec<u8>,
        /// Reject without writing or stopping the PTY when a foreground job owns the terminal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        only_if_idle: Option<bool>,
    },
    ResizeTerminal {
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    CloseTerminal {
        terminal_id: String,
    },
    Providers,
    AgentPermissions {
        agent: String,
    },
    AgentCommands {
        agent: String,
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider_selection: Option<ProviderSelection>,
        /// Added by the App outside the WebView for Provider-backed discovery.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider: Option<TurnProvider>,
    },
    Models {
        agent: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider_selection: Option<ProviderSelection>,
    },
    SaveProvider {
        provider: ProviderDraft,
    },
    DeleteProvider {
        id: String,
    },
    BindAgentProvider {
        agent: String,
        provider_id: Option<String>,
        target: Option<ProviderTarget>,
    },
    ProvidersForHost {
        host_id: String,
    },
    ForgetHostProviders {
        host_id: String,
    },
    BindHostAgentProvider {
        host_id: String,
        agent: String,
        provider_id: Option<String>,
    },
    /// Native-only export of the current local association for a remote host.
    ExportHostAgentProvider {
        host_id: String,
        agent: String,
    },
    ModelsForProvider {
        agent: String,
        model: Option<String>,
        project_id: Option<String>,
        provider: Option<Provider>,
        #[serde(default, skip_serializing_if = "AgentEnvironment::is_empty")]
        environment: AgentEnvironment,
    },
    Session {
        session_id: String,
    },
    SyncAgentProvider {
        agent: String,
        snapshot: Option<ProviderSnapshot>,
    },
    AddProject {
        path: String,
        #[serde(default)]
        name: Option<String>,
    },
    RenameProject {
        project_id: String,
        name: String,
    },
    UpdateProject {
        project_id: String,
        name: String,
        path: String,
    },
    RemoveProject {
        project_id: String,
    },
    BrowseDirectories {
        path: Option<String>,
    },
    Sessions {
        project_id: String,
    },
    PinnedSessions,
    RecentSessions {
        before: Option<RecentCursor>,
    },
    /// Host-local unarchived (or optionally archived) conversation catalog.
    LocalSessionCatalog {
        #[serde(default)]
        query: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
        #[serde(default)]
        include_archived: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        session_ids: Option<Vec<String>>,
    },
    /// Host-local conversation overview with paginated turn digests.
    LocalSessionOverview {
        session_id: String,
        #[serde(default)]
        turn_offset: Option<u32>,
        #[serde(default)]
        turn_limit: Option<u32>,
    },
    /// Host-local single-turn inspection including tool, change, and subagent digests.
    LocalSessionTurnDetail {
        session_id: String,
        turn_index: u32,
    },
    /// Host-local keyword search across visible conversations or within one session.
    LocalSessionSearch {
        query: String,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        session_ids: Option<Vec<String>>,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Capture a bounded redacted snapshot of a session on this host for cross-host staging.
    LocalSessionSnapshot {
        session_id: String,
    },
    /// Stage redacted cross-host session snapshots on the execution host for offline fallback.
    StagePeerSessionSnapshots {
        snapshots: Vec<CachedSessionSnapshot>,
    },
    /// Host-local live execution, queue, and approval/question status for one session.
    LocalSessionLiveStatus {
        session_id: String,
    },
    /// Native/peer-only: append a provenance-tagged Notice event and mark unread on target session.
    DeliverPeerSessionNotice {
        session_id: String,
        caller: PeerSessionCaller,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        notice_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        start_budget_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        sent_offset_ms: Option<u64>,
    },
    /// Native/peer-only: admit a provenance-tagged turn or FIFO queued message on target session.
    DeliverPeerSessionMessage {
        session_id: String,
        request_id: String,
        caller: PeerSessionCaller,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider: Option<TurnProvider>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        start_budget_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        sent_offset_ms: Option<u64>,
    },
    /// Native/peer-only: subscribe to target session's active turn completion.
    WatchPeerSession {
        session_id: String,
        caller: PeerSessionCaller,
        mode: PeerWatchMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        start_budget_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        sent_offset_ms: Option<u64>,
    },
    /// Host-wide incremental session state watermark sync (`Hello.incremental_sync`).
    SyncSessionStates {
        server_id: String,
        #[ts(type = "number")]
        after_state_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number")]
        after_runtime_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        active_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number")]
        wait_ms: Option<u64>,
    },
    /// Subscribe this multiplexed connection to push `ServerEvent::SessionStates` deltas
    /// and immediately return the catch-up `Response::SessionStates` from the given watermarks.
    SubscribeHost {
        server_id: String,
        #[ts(type = "number")]
        after_state_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number")]
        after_runtime_seq: Option<u64>,
    },
    /// Select or clear the single foreground conversation that receives pushed
    /// `ServerEvent::SessionEvents` on this multiplexed connection. Unfocused conversations
    /// only receive Layer-1 status/unread updates and never push transcript bodies.
    SetFocusSession {
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        after_seq: Option<f64>,
    },
    RenameSession {
        session_id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider: Option<TurnProvider>,
    },
    PinSession {
        session_id: String,
        pinned: bool,
    },
    MarkSessionUnread {
        session_id: String,
        unread: bool,
        /// Event-sequence frontier the client had observed when it created a
        /// read receipt. When present, the server rejects a stale
        /// `unread: false` if the main conversation advanced before delivery.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_last_event_seq: Option<f64>,
        /// Global session-state frontier the client had observed when it
        /// created the receipt. A newer unread transition on this session or
        /// one of its side chats supersedes the stale receipt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_state_seq: Option<f64>,
    },
    ArchiveSession {
        session_id: String,
        archived: bool,
    },
    CreateSession {
        project_id: String,
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider_selection: Option<ProviderSelection>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider_name: Option<String>,
    },
    /// Open the latest side chat, or idempotently create one with an explicit ID.
    OpenSideChat {
        session_id: String,
        #[serde(default)]
        side_id: Option<String>,
    },
    SideChats {
        session_id: String,
    },
    SideChatHistory {
        session_id: String,
        before: Option<String>,
    },
    /// Current managed actors, independent of the project's bounded chat history.
    ProjectAgentSessions {
        project_id: String,
        after: Option<String>,
    },
    /// Open/resume the native Agent without sending a prompt. Idempotent.
    OpenAgentSession {
        session_id: String,
        #[serde(default)]
        #[ts(optional)]
        provider: Option<TurnProvider>,
    },
    /// Release the session's local native process and its managed process group.
    CloseAgentSession {
        session_id: String,
        /// Idle bulk close must recheck atomically in the session actor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        only_if_idle: Option<bool>,
    },
    /// The user has verified that the side chat's background writes have stopped.
    ConfirmSideWritesEnded {
        session_id: String,
        /// Latest side_write_pending operation ID observed during verification.
        request_id: String,
    },
    /// The user has verified that the native process and its work stopped.
    ConfirmAgentClosed {
        session_id: String,
        close_id: String,
    },
    SendQueued {
        #[serde(default)]
        #[ts(optional)]
        provider: Option<TurnProvider>,
        session_id: String,
        request_id: String,
        text: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<Effort>,
        #[serde(default)]
        permission_mode: Option<String>,
    },
    MessageQueue {
        session_id: String,
    },
    /// Compare the complete pending order before replacing it atomically.
    ReorderMessageQueue {
        session_id: String,
        expected: Vec<String>,
        order: Vec<String>,
    },
    TakeQueuedMessage {
        session_id: String,
        request_id: String,
        revision: u32,
    },
    DispatchQueuedMessage {
        #[serde(default)]
        interrupt: bool,
        session_id: String,
        request_id: String,
        revision: u32,
        provider: Option<TurnProvider>,
    },
    EditQueuedMessage {
        session_id: String,
        request_id: String,
        revision: u32,
        text: String,
    },
    CancelQueuedMessage {
        session_id: String,
        request_id: String,
        revision: u32,
    },
    ClearMessageQueue {
        session_id: String,
    },
    ResumeMessageQueue {
        session_id: String,
        provider: Option<TurnProvider>,
    },
    Send {
        #[serde(default)]
        #[ts(optional)]
        provider: Option<TurnProvider>,
        session_id: String,
        request_id: String,
        text: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<Effort>,
        #[serde(default)]
        permission_mode: Option<String>,
    },
    /// Bounded history window, newest first when before is absent.
    History {
        session_id: String,
        before: Option<f64>,
    },
    Poll {
        session_id: String,
        after: f64,
    },
    /// Capability-gated incremental/long-polling variant of `Poll` (`Hello.incremental_sync`).
    PollSync {
        session_id: String,
        after: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        ack_session_rev: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        ack_prediction_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number")]
        wait_ms: Option<u64>,
    },
    /// Streams one persisted event's full payload in frame-safe chunks.
    EventContent {
        session_id: String,
        seq: f64,
        offset: usize,
    },
    Subagents {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        offset: Option<usize>,
    },
    SubagentTranscript {
        session_id: String,
        task_id: String,
    },
    SubagentHistory {
        #[serde(default)]
        #[ts(optional)]
        provider: Option<TurnProvider>,
        session_id: String,
        task_id: String,
        after: Option<f64>,
        source: Option<String>,
    },
    AnswerQuestion {
        session_id: String,
        request_id: String,
        answers: Option<Vec<QuestionAnswer>>,
    },
    Approve {
        session_id: String,
        request_id: String,
        allow: bool,
    },
    Cancel {
        session_id: String,
    },
    Files {
        project_id: String,
        path: String,
    },
    BeginAttachment {
        name: String,
        #[ts(type = "number")]
        size: u64,
    },
    AttachmentChunk {
        id: String,
        #[ts(type = "number")]
        offset: u64,
        data: Vec<u8>,
    },
    /// Base64-encoded attachment chunk (`Hello.binary_base64`).
    AttachmentChunkBase64 {
        id: String,
        #[ts(type = "number")]
        offset: u64,
        data_base64: String,
    },
    FinishAttachment {
        id: String,
    },
    AbortAttachment {
        id: String,
    },
    ResolveReference {
        project_id: String,
        path: String,
    },
    ReferenceAccess {
        project_id: String,
    },
    RevokeReferenceAccess {
        project_id: String,
        path: String,
    },
    ReadFile {
        project_id: String,
        path: String,
    },
    Diff {
        project_id: String,
    },
    Changes {
        project_id: String,
    },
    GitRepositories {
        project_id: String,
    },
    GitInfo {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        repo_path: Option<String>,
    },
    GitCommits {
        project_id: String,
        head: Option<String>,
        offset: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        repo_path: Option<String>,
    },
    GitReview {
        project_id: String,
        scope: GitReviewScope,
        base: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        repo_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        ack_rev: Option<String>,
    },
    GitReviewDiff {
        project_id: String,
        scope: GitReviewScope,
        base: Option<String>,
        head: Option<String>,
        path: String,
        full_context: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        repo_path: Option<String>,
    },
    ChangeSummary {
        project_id: String,
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        ack_rev: Option<String>,
    },
    UndoTurnChanges {
        session_id: String,
        request_id: String,
    },
    TurnChangeSummary {
        session_id: String,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u32>,
    },
    LastTurnChanges {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    TurnChangeDiff {
        session_id: String,
        request_id: String,
        path: String,
    },
    TaskChangeDiff {
        session_id: String,
        path: String,
    },
    /// Global skill management. Legacy project_id values must be absent/null.
    Skills {
        project_id: Option<String>,
    },
    SkillDetail {
        project_id: Option<String>,
        id: String,
    },
    SetSkillState {
        project_id: Option<String>,
        id: String,
        state: SkillState,
        expected_state: SkillState,
    },
    InstallSkill {
        project_id: Option<String>,
        scope: SkillScope,
        path: String,
    },
    ImportSkillFiles {
        name: String,
        files: Vec<SkillImportFile>,
    },
    SkillInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        provider: Option<TurnProvider>,
        session_id: String,
        name: String,
    },
    Sources {
        session_id: String,
    },
    PreviewSource {
        project_id: String,
        session_id: Option<String>,
        path: String,
        #[ts(type = "number")]
        offset: u64,
    },
    /// Read one raster image rendered inside a conversation reply. Unlike
    /// `PreviewSource` this never consults or writes the per-project
    /// reference grants: message images stay display-only regardless of what
    /// the reply text points at, and reading one leaves no persisted access.
    PreviewMessageImage {
        project_id: String,
        path: String,
        #[ts(type = "number")]
        offset: u64,
    },
    /// Read one raster-image version from the same comparison as the diff.
    PreviewChange {
        target: ChangePreviewTarget,
        path: String,
        before: bool,
        #[ts(type = "number")]
        offset: u64,
    },
    ChangeDiff {
        project_id: String,
        path: String,
        section: ChangeSection,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSection {
    Unstaged,
    Staged,
    Untracked,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChangePreviewTarget {
    Git {
        project_id: String,
        scope: GitReviewScope,
        base: Option<String>,
        head: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        repo_path: Option<String>,
    },
    Task {
        session_id: String,
    },
    Turn {
        session_id: String,
        request_id: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ImagePreviewChunk {
    #[serde(default)]
    pub data: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub data_base64: Option<String>,
    pub mime_type: String,
    #[ts(type = "number")]
    pub size: u64,
    #[ts(type = "number")]
    pub next: u64,
    pub has_more: bool,
    /// Changes across live-file edits, stable for immutable objects.
    pub version: String,
    pub sha256: Option<String>,
}
/// Agent-neutral blocks inside ToolResult.content arrays. Native adapters own conversion.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolOutputBlock {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        data_base64: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UserQuestion {
    pub id: String,
    pub header: String,
    pub text: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct QuestionAnswer {
    pub question_id: String,
    pub option_indices: Vec<u32>,
    pub text: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitChange {
    pub path: String,
    pub previous_path: Option<String>,
    pub section: ChangeSection,
    pub status: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GitReviewScope {
    Branch,
    Commit,
    Worktree,
    Unstaged,
    Staged,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitRef {
    pub name: String,
    pub full_name: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitCommit {
    pub oid: String,
    pub subject: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GitRepositoryKind {
    Root,
    Repository,
    Submodule,
    Worktree,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitRepository {
    pub path: String,
    pub name: String,
    pub kind: GitRepositoryKind,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitInfo {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub default_base: Option<String>,
    pub refs: Vec<GitRef>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub repositories: Option<Vec<GitRepository>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub repositories_truncated: Option<bool>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitReviewFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub status: String,
    pub added: Option<u32>,
    pub removed: Option<u32>,
    pub binary: bool,
    pub untracked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub diff_key: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitReview {
    /// Resolved commits pin a branch comparison even after refs move.
    pub base: Option<String>,
    pub head: Option<String>,
    pub entries: Vec<GitReviewFile>,
    pub added: u32,
    pub removed: u32,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub unchanged: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TaskChange {
    pub path: String,
    pub status: String,
    pub added: Option<u32>,
    pub removed: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub diff_key: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChangeSummary {
    pub entries: Vec<TaskChange>,
    /// Complete captured count; entries are a bounded presentation page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_files: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    pub added: u32,
    pub removed: u32,
    pub binary_files: u32,
    pub truncated: bool,
    pub baseline_at: Option<f64>,
    pub unavailable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub unchanged: Option<bool>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TurnUndoStatus {
    Ready,
    Reverted,
    Unknown,
}
/// Frozen worktree delta between admission and the main result/confirmed stop.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TurnChanges {
    pub request_id: String,
    pub summary: ChangeSummary,
    pub interrupted: bool,
    pub background_pending: bool,
    pub undo: TurnUndoStatus,
    /// Why these stored snapshots cannot be restored on this host; absent on older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub undo_unavailable: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    File,
    Directory,
    Tool,
    Connector,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TaskSource {
    pub id: String,
    pub name: String,
    pub kind: SourceKind,
    pub path: Option<String>,
    pub mime_type: Option<String>,
    pub tools: Vec<String>,
    pub uses: u32,
}

/// Host capabilities default to supported so older Servers keep working; new
/// Servers report an explicit `false` for a capability they cannot serve yet.
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Response {
    RecentSessions {
        sessions: Vec<RecentSession>,
        next: Option<RecentCursor>,
    },
    SessionCatalog {
        sessions: Vec<SessionSummaryItem>,
        #[serde(default)]
        warnings: Vec<String>,
    },
    SessionOverview {
        overview: Box<SessionOverview>,
    },
    SessionTurnDetail {
        turn: Box<SessionTurnDetail>,
    },
    SessionSearch {
        hits: Vec<SessionSearchHit>,
        #[serde(default)]
        warnings: Vec<String>,
    },
    SessionSnapshot {
        snapshot: Box<CachedSessionSnapshot>,
    },
    SessionLiveStatus {
        status: Box<SessionLiveStatus>,
    },
    PeerSessionDelivered {
        outcome: Box<SessionSendOutcome>,
    },
    PeerSessionWatched {
        outcome: Box<SessionWatchOutcome>,
    },
    SessionStates {
        server_id: String,
        #[ts(type = "number")]
        state_seq: u64,
        #[ts(type = "number")]
        runtime_seq: u64,
        reset: bool,
        patches: Vec<SessionStatePatch>,
        upserts: Vec<SessionStateUpsert>,
    },
    SideChatHistory {
        sessions: Vec<Session>,
        next: Option<String>,
    },
    ProjectAgentSessions {
        sessions: Vec<Session>,
        next: Option<String>,
    },
    LastTurnChanges {
        changes: Option<TurnChanges>,
    },
    TurnChanges {
        changes: TurnChanges,
    },
    ChangeSummary {
        summary: ChangeSummary,
    },
    Skills {
        skills: Vec<ManagedSkill>,
        warnings: Vec<String>,
        truncated: bool,
    },
    SkillDetail {
        skill: ManagedSkill,
        markdown: String,
    },
    SkillInfo {
        skill: Option<SkillInfo>,
    },
    Sources {
        entries: Vec<TaskSource>,
        truncated: bool,
    },
    SourcePreview {
        #[serde(default)]
        data: Vec<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        data_base64: Option<String>,
        mime_type: String,
        #[ts(type = "number")]
        size: u64,
        #[ts(type = "number")]
        next: u64,
        has_more: bool,
    },
    SourceDirectory {
        entries: Vec<FileEntry>,
        truncated: bool,
    },
    ChangePreview {
        /// None means this side does not exist (added/deleted file).
        chunk: Option<ImagePreviewChunk>,
    },
    Subagents {
        tasks: Vec<Subagent>,
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        next_offset: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reset: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        background_tasks: Option<Vec<BackgroundTask>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        settled_background_tasks: Option<Vec<BackgroundTask>>,
    },
    SubagentTranscript {
        events: Vec<Event>,
        truncated: bool,
    },
    SubagentHistory {
        #[serde(default)]
        #[ts(optional)]
        prompt: Option<String>,
        events: Vec<Event>,
        has_more: bool,
        after: Option<f64>,
        source_has_more: bool,
        incomplete: bool,
        source: String,
    },
    Changes {
        entries: Vec<GitChange>,
        truncated: bool,
    },
    GitRepositories {
        repositories: Vec<GitRepository>,
        truncated: bool,
    },
    GitInfo {
        info: GitInfo,
    },
    GitCommits {
        head: Option<String>,
        commits: Vec<GitCommit>,
        has_more: bool,
    },
    GitReview {
        review: GitReview,
    },
    AgentPermissions {
        modes: Vec<AgentPermissionMode>,
    },
    AgentCommands {
        commands: Vec<AgentSlashCommand>,
    },
    Terminals {
        terminals: Vec<TerminalInfo>,
    },
    Terminal {
        terminal: TerminalInfo,
    },
    TerminalOutput {
        terminal: TerminalInfo,
        #[serde(default)]
        data: Vec<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        data_base64: Option<String>,
        next: f64,
        has_more: bool,
        truncated: bool,
    },
    TerminalWorkdir {
        project_cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        agent_cwd: Option<String>,
    },
    Models {
        models: Vec<String>,
        provider: Option<String>,
        default_model: Option<String>,
        effort_levels: Vec<Effort>,
        /// Display metadata only; keys remain the original selectable model IDs.
        #[serde(default)]
        model_labels: std::collections::BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        model_variants: Option<std::collections::BTreeMap<String, Vec<ModelVariant>>>,
    },
    /// Native-only response. Must never be forwarded to the WebView.
    ProviderSnapshot {
        snapshot: Option<ProviderSnapshot>,
        #[serde(default)]
        configured: bool,
    },
    Providers {
        providers: Vec<Provider>,
        bindings: Vec<AgentProviderBinding>,
    },
    ComposerPrediction {
        session_id: String,
        status: ComposerPredictionStatus,
        /// Durable Send identity of the successfully completed ordinary main turn.
        source_request_id: Option<String>,
        generation_id: Option<String>,
        suggestion: Option<String>,
    },
    Hello {
        version: u32,
        server_id: String,
        #[serde(default)]
        composer_predictions: bool,
        /// Absent on older hosts; clients must not infer it from their own OS.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path_syntax: Option<PathSyntax>,
        agents: Vec<AgentInfo>,
        #[serde(default)]
        permission_settings: bool,
        #[serde(default)]
        custom_agent_environment: bool,
        #[serde(default)]
        history_window: bool,
        #[serde(default)]
        skill_management: bool,
        #[serde(default)]
        skill_file_import: bool,
        #[serde(default)]
        change_preview: bool,
        #[serde(default)]
        side_chat_controls: bool,
        #[serde(default)]
        claude_side_chat: bool,
        #[serde(default)]
        side_chat_inherit_permission: bool,
        #[serde(default)]
        peer_sessions: bool,
        #[serde(default)]
        incremental_sync: bool,
        #[serde(default)]
        binary_base64: bool,
        #[serde(default)]
        multiplexed_rpc: bool,
        #[serde(default)]
        long_poll: bool,
        #[serde(default)]
        event_stream: bool,
        #[serde(default = "default_true")]
        terminal: bool,
        #[serde(default = "default_true")]
        undo: bool,
    },
    Projects {
        projects: Vec<Project>,
    },
    Project {
        project: Project,
    },
    ProjectUpdated {
        project: Project,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        closed_session_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        closed_terminal_ids: Vec<String>,
    },
    Sessions {
        sessions: Vec<Session>,
    },
    Session {
        session: Session,
    },
    QueuedMessageTaken {
        entry: QueuedMessage,
    },
    MessageQueued {
        duplicate: bool,
    },
    MessageQueue {
        entries: Vec<QueuedMessage>,
        paused: bool,
        reason: Option<String>,
    },
    Accepted {
        duplicate: bool,
    },
    History {
        events: Vec<Event>,
        session: Session,
        /// More earlier events exist. Events are returned in ascending order.
        has_more: bool,
        /// Fetch an earlier window before revealing a split text or pending approval.
        needs_earlier: bool,
        /// Exclusive raw-event cursor, independent of compacted text event IDs.
        before: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        composer_prediction: Option<ComposerPredictionSnapshot>,
    },
    Events {
        events: Vec<Event>,
        session: Session,
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        composer_prediction: Option<ComposerPredictionSnapshot>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        session_rev: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        prediction_unchanged: Option<bool>,
    },
    EventContent {
        encoding: ContentEncoding,
        chunk: String,
        /// Total payload bytes; chunks concatenate to exactly this length.
        total: usize,
        /// Byte offset of the next chunk; None marks the payload complete.
        next: Option<usize>,
    },
    Files {
        entries: Vec<FileEntry>,
    },
    AttachmentUpload {
        id: String,
    },
    FileReference {
        entry: FileEntry,
    },
    ReferenceAccess {
        entries: Vec<FileEntry>,
        truncated: bool,
    },
    Directories {
        path: String,
        /// Native basename (or root label), absent on older hosts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        name: Option<String>,
        parent: Option<String>,
        entries: Vec<FileEntry>,
        truncated: bool,
    },
    Content {
        text: String,
        truncated: bool,
    },
    SideChatClosed,
    Ok,
    Error {
        code: String,
        message: String,
    },
}

impl Response {
    /// Convert raw byte slices in binary preview/terminal responses into Base64 strings
    /// so JSON serialization shrinks by ~65% over SSH and IPC.
    pub fn encode_binary_base64(&mut self) {
        use base64::Engine as _;
        match self {
            Self::SourcePreview {
                data, data_base64, ..
            }
            | Self::TerminalOutput {
                data, data_base64, ..
            } if data_base64.is_none() && !data.is_empty() => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&*data);
                data.clear();
                *data_base64 = Some(encoded);
            }
            Self::ChangePreview { chunk: Some(chunk) }
                if chunk.data_base64.is_none() && !chunk.data.is_empty() =>
            {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&chunk.data);
                chunk.data.clear();
                chunk.data_base64 = Some(encoded);
            }
            _ => {}
        }
    }

    /// Populate `data` from `data_base64` for Rust callers of `Client::request()`.
    pub fn decode_binary_base64(&mut self) -> Result<(), base64::DecodeError> {
        use base64::Engine as _;
        match self {
            Self::SourcePreview {
                data, data_base64, ..
            }
            | Self::TerminalOutput {
                data, data_base64, ..
            } if data.is_empty() => {
                if let Some(encoded) = data_base64.take() {
                    *data = base64::engine::general_purpose::STANDARD.decode(encoded)?;
                }
            }
            Self::ChangePreview { chunk: Some(chunk) } if chunk.data.is_empty() => {
                if let Some(encoded) = chunk.data_base64.take() {
                    chunk.data = base64::engine::general_purpose::STANDARD.decode(encoded)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Unsolicited server-pushed event emitted over a multiplexed connection (`Hello.event_stream`).
/// Clients pair server push with watermark reconciliation (`SyncSessionStates` / `PollSync`) as
/// a client-initiated compensation safety net so no completion hint or event is ever lost.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerEvent {
    /// Layer 1 (host-wide): lightweight state, unread, and metadata delta for all sessions.
    /// Never includes message transcripts, tool outputs, diffs, or subagent logs.
    SessionStates {
        server_id: String,
        #[ts(type = "number")]
        state_seq: u64,
        #[ts(type = "number")]
        runtime_seq: u64,
        reset: bool,
        patches: Vec<SessionStatePatch>,
        upserts: Vec<SessionStateUpsert>,
    },
    /// Layer 2 (focused conversation only): coalesced live events and session snapshot for
    /// the single conversation selected via `Request::SetFocusSession`.
    SessionEvents {
        session_id: String,
        session: Box<Session>,
        events: Vec<Event>,
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        composer_prediction: Option<ComposerPredictionSnapshot>,
    },
    /// Backpressure or lag signal asking the client to run a bounded watermark catch-up.
    /// An empty `session_id` requests a host-wide `SyncSessionStates` reconciliation.
    SessionResyncRequired { session_id: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn composer_prediction_is_read_only_and_legacy_hello_disables_it() {
        let request: Request = serde_json::from_value(serde_json::json!({
            "method":"composer_prediction","session_id":"session"
        }))
        .unwrap();
        assert!(
            matches!(request, Request::ComposerPrediction { session_id } if session_id == "session")
        );
        let old: Response = serde_json::from_value(serde_json::json!({
            "kind":"hello","version":1,"server_id":"old","agents":[]
        }))
        .unwrap();
        assert!(matches!(
            old,
            Response::Hello {
                composer_predictions: false,
                ..
            }
        ));
    }

    #[test]
    fn composer_prediction_snapshot_round_trips_inside_main_reads() {
        let session = serde_json::json!({"id":"s","project_id":"p","title":"task","agent":"codex","native_id":null,"status":"completed","created_at":1});
        let snapshot = serde_json::json!({"status":"ready","source_request_id":"source","source_user_seq":10.0,"generation_id":"generation","suggestion":"运行测试"});
        for kind in ["history", "events"] {
            let mut value = serde_json::json!({"kind":kind,"session":session,"events":[],"has_more":false,"needs_earlier":false,"before":null});
            let legacy: Response = serde_json::from_value(value.clone()).unwrap();
            assert!(
                serde_json::to_value(legacy)
                    .unwrap()
                    .get("composer_prediction")
                    .is_none()
            );
            value["composer_prediction"] = snapshot.clone();
            let response: Response = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(
                serde_json::to_value(response).unwrap()["composer_prediction"],
                snapshot
            );
            value["composer_prediction"] = serde_json::Value::Null;
            let response: Response = serde_json::from_value(value).unwrap();
            assert!(
                serde_json::to_value(response)
                    .unwrap()
                    .get("composer_prediction")
                    .is_none()
            );
        }
    }

    #[test]
    fn configured_agent_environment_round_trips_and_debug_hides_values() {
        let value = serde_json::json!({"kind":"configured","snapshot":{
            "provider":null,"environment":{"HTTP_PROXY":"http://proxy.test:7890","TOKEN":"hidden-credential"}
        }});
        let config: TurnProvider = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&config).unwrap(), value);
        assert!(!format!("{config:?}").contains("hidden-credential"));
        assert!(!format!("{config:?}").contains("proxy.test"));
        let old: Response = serde_json::from_value(serde_json::json!({
            "kind":"hello","version":1,"server_id":"old","agents":[]
        }))
        .unwrap();
        assert!(matches!(
            old,
            Response::Hello {
                custom_agent_environment: false,
                ..
            }
        ));
        let request: Request = serde_json::from_value(serde_json::json!({
            "method":"models_for_provider","agent":"codex","provider":null,"model":null,"project_id":null
        })).unwrap();
        assert!(
            matches!(request, Request::ModelsForProvider { environment, .. } if environment.is_empty())
        );
    }
    #[test]
    fn skill_capability_is_explicit_and_defaults_to_unsupported_for_older_servers() {
        let legacy =
            serde_json::json!({"kind":"hello","version":1,"server_id":"legacy","agents":[]});
        assert!(matches!(
            serde_json::from_value::<Response>(legacy.clone()).unwrap(),
            Response::Hello {
                skill_management: false,
                skill_file_import: false,
                change_preview: false,
                side_chat_inherit_permission: false,
                peer_sessions: false,
                ..
            }
        ));
        let mut current = legacy;
        current["skill_management"] = serde_json::json!(true);
        current["skill_file_import"] = serde_json::json!(true);
        current["change_preview"] = serde_json::json!(true);
        current["side_chat_inherit_permission"] = serde_json::json!(true);
        current["peer_sessions"] = serde_json::json!(true);
        assert!(matches!(
            serde_json::from_value::<Response>(current).unwrap(),
            Response::Hello {
                skill_management: true,
                skill_file_import: true,
                change_preview: true,
                side_chat_inherit_permission: true,
                peer_sessions: true,
                ..
            }
        ));
    }

    #[test]
    fn subagent_roles_are_optional_for_old_history_and_preserved_on_the_wire() {
        let old = serde_json::json!({
            "id":"child", "native_id":"native", "tool_use_id":null,
            "title":"Review changes", "status":"completed", "summary":null,
            "last_tool":"Read", "started_at":1, "updated_at":2
        });
        let mut task: Subagent = serde_json::from_value(old).unwrap();
        assert_eq!(task.agent_type, None);
        task.agent_type = Some("review:code-reviewer".into());
        let encoded = serde_json::to_value(&task).unwrap();
        assert_eq!(encoded["agent_type"], "review:code-reviewer");
        let restored: Subagent = serde_json::from_value(encoded).unwrap();
        assert_eq!(restored.agent_type, task.agent_type);
        let update: SubagentUpdate = serde_json::from_value(serde_json::json!({
            "id":"child", "tool_use_id":null, "title":null,
            "status":"completed", "summary":null, "last_tool":null
        }))
        .unwrap();
        assert_eq!(update.agent_type, None);
    }
    #[test]
    fn contract_uses_explicit_tag_and_rejects_unknown_method() {
        let request: Request = serde_json::from_str(r#"{"method":"hello","version":1}"#).unwrap();
        assert!(matches!(
            request,
            Request::Hello {
                version: 1,
                timeout_profile: None
            }
        ));
        assert_eq!(
            serde_json::to_string(&Request::Hello {
                version: 1,
                timeout_profile: None,
            })
            .unwrap(),
            r#"{"method":"hello","version":1}"#
        );
        let scaled_hello: Request =
            serde_json::from_str(r#"{"method":"hello","version":1,"timeout_profile":"slow_disk"}"#)
                .unwrap();
        assert!(matches!(
            scaled_hello,
            Request::Hello {
                version: 1,
                timeout_profile: Some(TimeoutProfile::SlowDisk)
            }
        ));
        assert!(serde_json::from_str::<Request>(r#"{"method":"shell","command":"rm"}"#).is_err());
        assert!(!Status::Unknown.active());
        assert!(Status::Waiting.active());
        let minimal: Response = serde_json::from_value(serde_json::json!({
            "kind": "project_updated",
            "project": { "id": "p", "name": "Alpha", "path": "/tmp/alpha" }
        }))
        .unwrap();
        assert!(matches!(
            &minimal,
            Response::ProjectUpdated {
                closed_session_ids,
                closed_terminal_ids,
                ..
            } if closed_session_ids.is_empty() && closed_terminal_ids.is_empty()
        ));
        assert!(
            serde_json::to_value(&minimal)
                .unwrap()
                .get("closed_terminal_ids")
                .is_none()
        );
    }
    #[test]
    fn git_repository_selection_is_optional_for_legacy_peers_and_round_trips() {
        let legacy_info_req: Request =
            serde_json::from_value(serde_json::json!({"method":"git_info","project_id":"p"}))
                .unwrap();
        assert!(matches!(
            &legacy_info_req,
            Request::GitInfo {
                project_id,
                repo_path: None
            } if project_id == "p"
        ));
        assert!(
            serde_json::to_value(&legacy_info_req)
                .unwrap()
                .get("repo_path")
                .is_none()
        );

        let scoped_review_req = Request::GitReview {
            project_id: "p".into(),
            scope: GitReviewScope::Branch,
            base: None,
            repo_path: Some("continue".into()),
            ack_rev: None,
        };
        let encoded = serde_json::to_value(&scoped_review_req).unwrap();
        assert_eq!(encoded["repo_path"], "continue");
        assert!(matches!(
            serde_json::from_value::<Request>(encoded).unwrap(),
            Request::GitReview {
                repo_path: Some(path),
                ..
            } if path == "continue"
        ));

        let legacy_info_resp: Response = serde_json::from_value(serde_json::json!({
            "kind":"git_info",
            "info":{"branch":"main","head":null,"default_base":null,"refs":[],"truncated":false}
        }))
        .unwrap();
        assert!(matches!(
            &legacy_info_resp,
            Response::GitInfo {
                info: GitInfo {
                    repositories: None,
                    repositories_truncated: None,
                    ..
                }
            }
        ));
        assert!(
            serde_json::to_value(&legacy_info_resp).unwrap()["info"]
                .get("repositories")
                .is_none()
        );
    }
    #[test]
    fn hello_host_capabilities_default_to_supported_for_older_servers() {
        let response: Response = serde_json::from_str(
            r#"{"kind":"hello","version":1,"server_id":"s","agents":[],
                "permission_settings":true,"history_window":true}"#,
        )
        .unwrap();
        let Response::Hello {
            terminal,
            undo,
            path_syntax,
            ..
        } = response
        else {
            panic!("expected hello");
        };
        assert_eq!(path_syntax, None);
        assert!(terminal, "missing terminal capability must stay compatible");
        assert!(undo, "missing undo capability must stay compatible");
    }
    #[test]
    fn old_directory_listings_do_not_invent_a_native_name() {
        let response: Response = serde_json::from_str(
            r#"{"kind":"directories","path":"/tmp","parent":"/","entries":[],"truncated":false}"#,
        )
        .unwrap();
        assert!(matches!(response, Response::Directories { name: None, .. }));
    }
}

#[cfg(test)]
mod model_metadata_compatibility {
    use super::*;
    #[test]
    fn requests_and_responses_without_labels_remain_valid() {
        let request: Request =
            serde_json::from_str(r#"{"method":"models","agent":"claude","model":null}"#).unwrap();
        assert!(matches!(
            request,
            Request::Models {
                project_id: None,
                ..
            }
        ));
        let response: Response = serde_json::from_str(r#"{"kind":"models","models":["sonnet"],"provider":null,"default_model":null,"effort_levels":[]}"#).unwrap();
        assert!(
            matches!(response, Response::Models { model_labels, .. } if model_labels.is_empty())
        );
    }
}

#[cfg(test)]
mod session_projection_compatibility {
    use super::*;
    #[test]
    fn old_sessions_have_no_live_state_and_do_not_persist_it() {
        let mut session: Session = serde_json::from_str(r#"{"id":"s","project_id":"p","title":"old","agent":"claude","native_id":"old-native","status":"completed","created_at":1}"#).unwrap();
        assert_eq!(session.agent_session_open, None);
        assert_eq!(session.side_chat_status, None);
        let encoded = serde_json::to_value(&session).unwrap();
        assert!(encoded.get("agent_session_open").is_none());
        assert!(encoded.get("side_chat_status").is_none());

        session.side_chat_status = Some(Status::Running);
        let round_trip: Session =
            serde_json::from_value(serde_json::to_value(&session).unwrap()).unwrap();
        assert_eq!(round_trip.side_chat_status, Some(Status::Running));
    }

    #[test]
    fn binary_base64_and_incremental_capabilities_round_trip_and_default_false() {
        let legacy: Response = serde_json::from_value(serde_json::json!({
            "kind": "hello", "version": 1, "server_id": "legacy", "agents": []
        }))
        .unwrap();
        assert!(matches!(
            legacy,
            Response::Hello {
                incremental_sync: false,
                binary_base64: false,
                multiplexed_rpc: false,
                long_poll: false,
                event_stream: false,
                ..
            }
        ));

        let sub_req = Request::SubscribeHost {
            server_id: "srv-1".into(),
            after_state_seq: 42,
            after_runtime_seq: Some(7),
        };
        let sub_parsed: Request =
            serde_json::from_value(serde_json::to_value(&sub_req).unwrap()).unwrap();
        assert!(matches!(
            sub_parsed,
            Request::SubscribeHost {
                server_id,
                after_state_seq: 42,
                after_runtime_seq: Some(7),
            } if server_id == "srv-1"
        ));

        let focus_req = Request::SetFocusSession {
            session_id: Some("s1".into()),
            after_seq: Some(12.0),
        };
        let focus_parsed: Request =
            serde_json::from_value(serde_json::to_value(&focus_req).unwrap()).unwrap();
        assert!(matches!(
            focus_parsed,
            Request::SetFocusSession {
                session_id: Some(sid),
                after_seq: Some(seq),
            } if sid == "s1" && (seq - 12.0).abs() < f64::EPSILON
        ));

        let resync = ServerEvent::SessionResyncRequired {
            session_id: "s1".into(),
        };
        let resync_parsed: ServerEvent =
            serde_json::from_value(serde_json::to_value(&resync).unwrap()).unwrap();
        assert!(matches!(
            resync_parsed,
            ServerEvent::SessionResyncRequired { session_id } if session_id == "s1"
        ));

        let mut preview = Response::SourcePreview {
            data: vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
            data_base64: None,
            mime_type: "image/png".into(),
            size: 8,
            next: 8,
            has_more: false,
        };
        preview.encode_binary_base64();
        let json = serde_json::to_string(&preview).unwrap();
        assert!(json.contains("\"data_base64\":\"iVBORw0KGgo=\""));
        assert!(json.contains("\"data\":[]"));
        let mut decoded: Response = serde_json::from_str(&json).unwrap();
        decoded.decode_binary_base64().unwrap();
        assert!(matches!(
            decoded,
            Response::SourcePreview {
                data,
                data_base64: None,
                ..
            } if data == vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        ));

        let cached = TurnProvider::Cached {
            digest: "abc123".into(),
        };
        let wire = serde_json::to_value(&cached).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({"kind": "cached", "snapshot": {"digest": "abc123"}})
        );
        let parsed: TurnProvider = serde_json::from_value(wire).unwrap();
        assert!(matches!(parsed, TurnProvider::Cached { digest } if digest == "abc123"));
    }
}
