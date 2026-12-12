//! Unified, bounded timeout policy shared by desktop, client, and host server.
//!
//! Centralizes semantic RPC tiers, host-profile scaling (`Standard` / `SlowDisk` /
//! `HighLatency`), environment overrides, and mathematical invariants so inner server
//! budgets stay strictly below outer client budgets (eliminating client/server
//! timeout inversions across local, SSH, and peer-routing hops).
use crate::Request;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use ts_rs::TS;

/// Server-side upper bound on a single `Events` / `PollSync` long-poll wait.
pub const MAX_LONG_POLL_WAIT_MS: u64 = 10_000;

/// Pre-admission lock + routing budget for cross-host peer mutations.
pub const PEER_MUTATION_START_BUDGET_SECS: u64 = 12;

/// Host-level timeout profile selectable per machine in `hosts.json` / SSH Settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutProfile {
    /// Local NVMe or fast low-latency SSH hosts (1.0x baseline).
    #[default]
    Standard,
    /// Remote Devbox / FUSE / slow storage / large monorepos (2.0x baseline).
    SlowDisk,
    /// Cross-region high-RTT or heavily loaded storage hosts (3.0x baseline).
    HighLatency,
}

impl TimeoutProfile {
    /// Nominal scale factor applied to base budgets before safety clamping.
    pub const fn scale_multiplier(self) -> f64 {
        match self {
            Self::Standard => 1.0,
            Self::SlowDisk => 2.0,
            Self::HighLatency => 3.0,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::SlowDisk => "slow_disk",
            Self::HighLatency => "high_latency",
        }
    }

    /// Parse profile from env/config text, returning `None` on unrecognized values.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "default" | "normal" | "1x" => Some(Self::Standard),
            "slow_disk" | "slow-disk" | "devbox" | "2x" => Some(Self::SlowDisk),
            "high_latency" | "high-latency" | "slow" | "3x" => Some(Self::HighLatency),
            _ => None,
        }
    }
}

/// Semantic RPC latency class used to select matched client & server budgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RpcTier {
    /// Lightweight memory/SQLite reads and interactive terminal I/O.
    Fast,
    /// Blocking long-poll read (`Events` / `PollSync` with `wait_ms > 0`).
    LongPoll { wait_ms: u64 },
    /// Stateful control, process/session launch, handshake, approvals, and peer routing.
    Control,
    /// Heavy filesystem, Git review, snapshot summary, Undo, and Skill I/O.
    HeavyIo,
}

impl RpcTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::LongPoll { .. } => "long_poll",
            Self::Control => "control",
            Self::HeavyIo => "heavy_io",
        }
    }
}

/// Classify a typed wire `Request` into its semantic timeout tier.
/// Exhaustive match (no wildcard) guarantees every future RPC chooses a deliberate tier.
pub fn rpc_tier(request: &Request) -> RpcTier {
    match request {
        Request::PollSync { wait_ms, .. } => match *wait_ms {
            Some(ms) if ms > 0 => RpcTier::LongPoll {
                wait_ms: ms.min(MAX_LONG_POLL_WAIT_MS),
            },
            _ => RpcTier::Fast,
        },
        Request::Diff { .. }
        | Request::Changes { .. }
        | Request::ChangeSummary { .. }
        | Request::ChangeDiff { .. }
        | Request::TurnChangeSummary { .. }
        | Request::TurnChangeDiff { .. }
        | Request::TaskChangeDiff { .. }
        | Request::LastTurnChanges { .. }
        | Request::PreviewChange { .. }
        | Request::UndoTurnChanges { .. }
        | Request::GitRepositories { .. }
        | Request::GitInfo { .. }
        | Request::GitCommits { .. }
        | Request::GitReview { .. }
        | Request::GitReviewDiff { .. }
        | Request::Files { .. }
        | Request::ReadFile { .. }
        | Request::Sources { .. }
        | Request::PreviewSource { .. }
        | Request::PreviewMessageImage { .. }
        | Request::Skills { .. }
        | Request::SkillDetail { .. }
        | Request::SetSkillState { .. }
        | Request::InstallSkill { .. }
        | Request::ImportSkillFiles { .. } => RpcTier::HeavyIo,
        Request::Hello { .. }
        | Request::Send { .. }
        | Request::SendQueued { .. }
        | Request::ResumeMessageQueue { .. }
        | Request::TakeQueuedMessage { .. }
        | Request::DispatchQueuedMessage { .. }
        | Request::ReorderMessageQueue { .. }
        | Request::EditQueuedMessage { .. }
        | Request::CancelQueuedMessage { .. }
        | Request::ClearMessageQueue { .. }
        | Request::Approve { .. }
        | Request::AnswerQuestion { .. }
        | Request::Cancel { .. }
        | Request::OpenAgentSession { .. }
        | Request::CloseAgentSession { .. }
        | Request::ConfirmSideWritesEnded { .. }
        | Request::ConfirmAgentClosed { .. }
        | Request::ArchiveSession { .. }
        | Request::RenameSession { .. }
        | Request::RenameProject { .. }
        | Request::UpdateProject { .. }
        | Request::Models { .. }
        | Request::ModelsForProvider { .. }
        | Request::ProjectAgentPermissions { .. }
        | Request::AgentPermissions { .. }
        | Request::AgentCommands { .. }
        | Request::SkillInfo { .. }
        | Request::SubagentHistory { .. }
        | Request::SubagentTranscript { .. }
        | Request::DeliverPeerSessionNotice { .. }
        | Request::DeliverPeerSessionMessage { .. }
        | Request::WatchPeerSession { .. }
        | Request::TerminalWorkdir { .. }
        | Request::Providers
        | Request::ProvidersForHost { .. }
        | Request::SaveProvider { .. }
        | Request::DeleteProvider { .. }
        | Request::BindAgentProvider { .. }
        | Request::BindHostAgentProvider { .. }
        | Request::ForgetHostProviders { .. }
        | Request::ExportHostAgentProvider { .. }
        | Request::SyncAgentProvider { .. } => RpcTier::Control,
        Request::ComposerPrediction { .. }
        | Request::Projects
        | Request::Terminals { .. }
        | Request::CreateTerminal { .. }
        | Request::ReadTerminal { .. }
        | Request::WriteTerminal { .. }
        | Request::ResizeTerminal { .. }
        | Request::CloseTerminal { .. }
        | Request::AddProject { .. }
        | Request::RemoveProject { .. }
        | Request::BrowseDirectories { .. }
        | Request::Sessions { .. }
        | Request::PinnedSessions
        | Request::RecentSessions { .. }
        | Request::SyncSessionStates { .. }
        | Request::SubscribeHost { .. }
        | Request::SetFocusSession { .. }
        | Request::Session { .. }
        | Request::CreateSession { .. }
        | Request::PinSession { .. }
        | Request::MarkSessionUnread { .. }
        | Request::OpenSideChat { .. }
        | Request::SideChats { .. }
        | Request::SideChatHistory { .. }
        | Request::ProjectAgentSessions { .. }
        | Request::History { .. }
        | Request::Poll { .. }
        | Request::EventContent { .. }
        | Request::BeginAttachment { .. }
        | Request::AttachmentChunk { .. }
        | Request::AttachmentChunkBase64 { .. }
        | Request::FinishAttachment { .. }
        | Request::AbortAttachment { .. }
        | Request::ResolveReference { .. }
        | Request::ReferenceAccess { .. }
        | Request::RevokeReferenceAccess { .. }
        | Request::Subagents { .. }
        | Request::MessageQueue { .. }
        | Request::LocalSessionCatalog { .. }
        | Request::LocalSessionOverview { .. }
        | Request::LocalSessionTurnDetail { .. }
        | Request::LocalSessionSearch { .. }
        | Request::LocalSessionSnapshot { .. }
        | Request::LocalSessionLiveStatus { .. }
        | Request::StagePeerSessionSnapshots { .. } => RpcTier::Fast,
    }
}

/// Classify a serialized wire method name (including private lifecycle & peer requests).
pub fn rpc_tier_for_method(method: &str, wait_ms: Option<u64>) -> RpcTier {
    match method {
        "poll_sync" => match wait_ms {
            Some(ms) if ms > 0 => RpcTier::LongPoll {
                wait_ms: ms.min(MAX_LONG_POLL_WAIT_MS),
            },
            _ => RpcTier::Fast,
        },
        "diff"
        | "changes"
        | "change_summary"
        | "change_diff"
        | "turn_change_summary"
        | "turn_change_diff"
        | "task_change_diff"
        | "last_turn_changes"
        | "preview_change"
        | "undo_turn_changes"
        | "git_repositories"
        | "git_info"
        | "git_commits"
        | "git_review"
        | "git_review_diff"
        | "files"
        | "read_file"
        | "sources"
        | "preview_source"
        | "preview_message_image"
        | "skills"
        | "skill_detail"
        | "set_skill_state"
        | "install_skill"
        | "import_skill_files" => RpcTier::HeavyIo,
        "hello"
        | "prepare_upgrade"
        | "claim_resources"
        | "adopt_resources"
        | "close_owned_resources"
        | "send"
        | "send_queued"
        | "resume_message_queue"
        | "take_queued_message"
        | "dispatch_queued_message"
        | "reorder_message_queue"
        | "edit_queued_message"
        | "cancel_queued_message"
        | "clear_message_queue"
        | "approve"
        | "answer_question"
        | "cancel"
        | "open_agent_session"
        | "close_agent_session"
        | "confirm_side_writes_ended"
        | "confirm_agent_closed"
        | "archive_session"
        | "rename_session"
        | "rename_project"
        | "update_project"
        | "models"
        | "models_for_provider"
        | "agent_permissions"
        | "agent_commands"
        | "skill_info"
        | "subagent_history"
        | "subagent_transcript"
        | "deliver_peer_session_notice"
        | "deliver_peer_session_message"
        | "watch_peer_session"
        | "terminal_workdir"
        | "providers"
        | "providers_for_host"
        | "save_provider"
        | "delete_provider"
        | "bind_agent_provider"
        | "bind_host_agent_provider"
        | "forget_host_providers"
        | "export_host_agent_provider"
        | "sync_agent_provider" => RpcTier::Control,
        "server_status"
        | "register_peer_bridge"
        | "enable_multiplexing"
        | "composer_prediction"
        | "projects"
        | "terminals"
        | "create_terminal"
        | "read_terminal"
        | "write_terminal"
        | "resize_terminal"
        | "close_terminal"
        | "add_project"
        | "remove_project"
        | "browse_directories"
        | "sessions"
        | "pinned_sessions"
        | "recent_sessions"
        | "sync_session_states"
        | "subscribe_host"
        | "set_focus_session"
        | "session"
        | "create_session"
        | "pin_session"
        | "mark_session_unread"
        | "open_side_chat"
        | "side_chats"
        | "side_chat_history"
        | "project_agent_sessions"
        | "history"
        | "poll"
        | "event_content"
        | "begin_attachment"
        | "attachment_chunk"
        | "attachment_chunk_base64"
        | "finish_attachment"
        | "abort_attachment"
        | "resolve_reference"
        | "reference_access"
        | "revoke_reference_access"
        | "subagents"
        | "message_queue"
        | "local_session_catalog"
        | "local_session_overview"
        | "local_session_turn_detail"
        | "local_session_search"
        | "local_session_snapshot"
        | "local_session_live_status"
        | "stage_peer_session_snapshots" => RpcTier::Fast,
        // Unknown future methods default safely to Control rather than Fast.
        _ => RpcTier::Control,
    }
}

/// Complete, invariant-checked timeout policy for one host/connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeoutPolicy {
    pub profile: TimeoutProfile,
    /// Client RPC budget for `RpcTier::Fast` requests (default 10s).
    pub client_fast: Duration,
    /// Client RPC budget for `RpcTier::Control` requests (default 30s).
    pub client_control: Duration,
    /// Client RPC budget for `RpcTier::HeavyIo` requests (default 60s).
    pub client_heavy: Duration,
    /// Server inner budget for fast filesystem/directory operations (default 6s).
    pub server_fast: Duration,
    /// Server inner budget for stateful control operations (default 22s).
    pub server_control: Duration,
    /// Server inner budget for heavy Git/diff/preview/Undo operations (default 45s).
    pub server_heavy: Duration,
    /// Server inner budget for Git repository discovery scans (default 20s).
    pub server_git_discover: Duration,
    /// Server inner budget for Skill worker scans/imports (default 30s).
    pub server_skill_worker: Duration,
    /// Cross-host peer router client-mutex wait budget (default 6s).
    pub peer_lock_wait: Duration,
    /// Cross-host pre-admission mutation start budget (default 12s).
    pub peer_mutation_start: Duration,
    /// Cross-host `PeerHub::query` wait budget for read queries (strictly > `peer_lock_wait + client_control`).
    pub peer_read_wait: Duration,
    /// Cross-host `PeerHub::query` wait budget for mutation queries (strictly > `peer_mutation_start + client_control`).
    pub peer_mutation_wait: Duration,
    /// CLI socket read timeout for non-mutation peer queries (strictly > `peer_read_wait`).
    pub cli_read_timeout: Duration,
    /// CLI socket read timeout for mutation peer queries (strictly > `peer_mutation_wait`).
    pub cli_mutation_timeout: Duration,
    /// Snapshot stall timeout: fires only when zero files advance for this window (default 8s).
    pub snapshot_stall: Duration,
    /// Background async snapshot total cap for turn start/finish Undo baselines (default 60s).
    pub snapshot_max: Duration,
    /// Synchronous snapshot summary total cap for `ChangeSummary` RPC (default 40s, strictly < `server_heavy`).
    pub snapshot_sync_max: Duration,
    /// Git / directory inventory sub-budget inside snapshot capture/summary (default 25s).
    pub snapshot_inventory: Duration,
    /// Bounded worker thread count for parallel snapshot file hashing (clamped 1..=8).
    pub snapshot_workers: usize,
}

const MIN_SCALE: f64 = 0.5;
const MAX_SCALE: f64 = 4.0;

const MIN_CLIENT_FAST_MS: u64 = 3_000;
const MAX_CLIENT_FAST_MS: u64 = 60_000;
const MIN_CLIENT_CONTROL_MS: u64 = 10_000;
const MAX_CLIENT_CONTROL_MS: u64 = 180_000;
const MIN_CLIENT_HEAVY_MS: u64 = 20_000;
const MAX_CLIENT_HEAVY_MS: u64 = 300_000;

const MIN_SNAPSHOT_STALL_MS: u64 = 2_000;
const MAX_SNAPSHOT_STALL_MS: u64 = 60_000;
const MIN_SNAPSHOT_MAX_MS: u64 = 10_000;
const MAX_SNAPSHOT_MAX_MS: u64 = 300_000;
const MIN_SNAPSHOT_SYNC_MAX_MS: u64 = 8_000;
const MAX_SNAPSHOT_SYNC_MAX_MS: u64 = 240_000;
const MIN_SNAPSHOT_INVENTORY_MS: u64 = 5_000;
const MAX_SNAPSHOT_INVENTORY_MS: u64 = 180_000;

const MIN_SNAPSHOT_WORKERS: usize = 1;
const MAX_SNAPSHOT_WORKERS: usize = 8;

fn scale_ms(base_ms: u64, scale: f64, min_ms: u64, max_ms: u64) -> Duration {
    let clamped_scale = if scale.is_finite() {
        scale.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        1.0
    };
    let scaled = ((base_ms as f64) * clamped_scale).round();
    let ms = if scaled.is_finite() && scaled >= 0.0 {
        scaled as u64
    } else {
        base_ms
    };
    Duration::from_millis(ms.clamp(min_ms, max_ms))
}

fn default_snapshot_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(4, MAX_SNAPSHOT_WORKERS))
        .unwrap_or(4)
}

impl Default for TimeoutPolicy {
    fn default() -> Self {
        Self::for_profile(TimeoutProfile::Standard)
    }
}

impl TimeoutPolicy {
    /// Construct a policy for a host profile (`Standard`, `SlowDisk`, `HighLatency`).
    pub fn for_profile(profile: TimeoutProfile) -> Self {
        Self::with_scale(profile, profile.scale_multiplier())
    }

    /// Construct a policy using an explicit clamped scale multiplier (`0.5..=4.0`).
    pub fn with_scale(profile: TimeoutProfile, scale: f64) -> Self {
        let mut policy = Self {
            profile,
            client_fast: scale_ms(10_000, scale, MIN_CLIENT_FAST_MS, MAX_CLIENT_FAST_MS),
            client_control: scale_ms(30_000, scale, MIN_CLIENT_CONTROL_MS, MAX_CLIENT_CONTROL_MS),
            client_heavy: scale_ms(60_000, scale, MIN_CLIENT_HEAVY_MS, MAX_CLIENT_HEAVY_MS),
            server_fast: scale_ms(6_000, scale, 2_000, 45_000),
            server_control: scale_ms(22_000, scale, 5_000, 150_000),
            server_heavy: scale_ms(45_000, scale, 10_000, 260_000),
            server_git_discover: scale_ms(20_000, scale, 5_000, 120_000),
            server_skill_worker: scale_ms(30_000, scale, 8_000, 180_000),
            peer_lock_wait: Duration::from_secs(6),
            peer_mutation_start: Duration::from_secs(PEER_MUTATION_START_BUDGET_SECS),
            peer_read_wait: Duration::from_secs(42),
            peer_mutation_wait: Duration::from_secs(50),
            cli_read_timeout: Duration::from_secs(50),
            cli_mutation_timeout: Duration::from_secs(60),
            snapshot_stall: scale_ms(8_000, scale, MIN_SNAPSHOT_STALL_MS, MAX_SNAPSHOT_STALL_MS),
            snapshot_max: scale_ms(60_000, scale, MIN_SNAPSHOT_MAX_MS, MAX_SNAPSHOT_MAX_MS),
            snapshot_sync_max: scale_ms(40_000, scale, 8_000, 240_000),
            snapshot_inventory: scale_ms(25_000, scale, 5_000, 180_000),
            snapshot_workers: default_snapshot_workers(),
        };
        policy.normalize();
        policy
    }

    /// Build from process environment (`CONTINUE_TIMEOUT_*`, `CONTINUE_SNAPSHOT_*`).
    pub fn from_env() -> Self {
        Self::from_env_with_profile(None)
    }

    /// Build from an optional host profile, then apply any process env overrides.
    pub fn from_env_with_profile(host_profile: Option<TimeoutProfile>) -> Self {
        Self::from_lookup(host_profile, |key| std::env::var(key).ok())
    }

    /// Deterministic constructor using a caller-supplied env lookup (ideal for unit tests).
    pub fn from_lookup(
        host_profile: Option<TimeoutProfile>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let profile = lookup("CONTINUE_TIMEOUT_PROFILE")
            .as_deref()
            .and_then(TimeoutProfile::parse)
            .or(host_profile)
            .unwrap_or(TimeoutProfile::Standard);

        let scale = lookup("CONTINUE_TIMEOUT_SCALE")
            .as_deref()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| profile.scale_multiplier());

        let mut policy = Self::with_scale(profile, scale);

        if let Some(ms) = parse_duration_ms(
            &lookup,
            "CONTINUE_TIMEOUT_FAST_SECS",
            "CONTINUE_TIMEOUT_FAST_MS",
        ) {
            let clamped = ms.clamp(MIN_CLIENT_FAST_MS, MAX_CLIENT_FAST_MS);
            policy.client_fast = Duration::from_millis(clamped);
            policy.server_fast =
                Duration::from_millis((clamped.saturating_mul(6) / 10).clamp(2_000, 45_000));
        }
        if let Some(ms) = parse_duration_ms(
            &lookup,
            "CONTINUE_TIMEOUT_CONTROL_SECS",
            "CONTINUE_TIMEOUT_CONTROL_MS",
        ) {
            let clamped = ms.clamp(MIN_CLIENT_CONTROL_MS, MAX_CLIENT_CONTROL_MS);
            policy.client_control = Duration::from_millis(clamped);
            policy.server_control =
                Duration::from_millis((clamped.saturating_mul(22) / 30).clamp(5_000, 150_000));
        }
        if let Some(ms) = parse_duration_ms(
            &lookup,
            "CONTINUE_TIMEOUT_HEAVY_SECS",
            "CONTINUE_TIMEOUT_HEAVY_MS",
        ) {
            let clamped = ms.clamp(MIN_CLIENT_HEAVY_MS, MAX_CLIENT_HEAVY_MS);
            policy.client_heavy = Duration::from_millis(clamped);
            policy.server_heavy =
                Duration::from_millis((clamped.saturating_mul(3) / 4).clamp(10_000, 260_000));
            policy.server_git_discover = Duration::from_millis((clamped / 3).clamp(5_000, 120_000));
            policy.server_skill_worker = Duration::from_millis((clamped / 2).clamp(8_000, 180_000));
            policy.snapshot_sync_max = Duration::from_millis(
                (clamped.saturating_mul(2) / 3)
                    .clamp(MIN_SNAPSHOT_SYNC_MAX_MS, MAX_SNAPSHOT_SYNC_MAX_MS),
            );
            policy.snapshot_inventory = Duration::from_millis(
                (clamped.saturating_mul(5) / 12)
                    .clamp(MIN_SNAPSHOT_INVENTORY_MS, MAX_SNAPSHOT_INVENTORY_MS),
            );
        }
        if let Some(ms) = parse_duration_ms(
            &lookup,
            "CONTINUE_SNAPSHOT_STALL_SECS",
            "CONTINUE_SNAPSHOT_STALL_MS",
        ) {
            policy.snapshot_stall =
                Duration::from_millis(ms.clamp(MIN_SNAPSHOT_STALL_MS, MAX_SNAPSHOT_STALL_MS));
        }
        if let Some(ms) = parse_duration_ms(
            &lookup,
            "CONTINUE_SNAPSHOT_MAX_SECS",
            "CONTINUE_SNAPSHOT_MAX_MS",
        ) {
            policy.snapshot_max =
                Duration::from_millis(ms.clamp(MIN_SNAPSHOT_MAX_MS, MAX_SNAPSHOT_MAX_MS));
        }
        if let Some(ms) = parse_duration_ms(
            &lookup,
            "CONTINUE_SNAPSHOT_SYNC_MAX_SECS",
            "CONTINUE_SNAPSHOT_SYNC_MAX_MS",
        ) {
            policy.snapshot_sync_max =
                Duration::from_millis(ms.clamp(MIN_SNAPSHOT_SYNC_MAX_MS, MAX_SNAPSHOT_SYNC_MAX_MS));
        }
        if let Some(ms) = parse_duration_ms(
            &lookup,
            "CONTINUE_SNAPSHOT_INVENTORY_SECS",
            "CONTINUE_SNAPSHOT_INVENTORY_MS",
        ) {
            policy.snapshot_inventory = Duration::from_millis(
                ms.clamp(MIN_SNAPSHOT_INVENTORY_MS, MAX_SNAPSHOT_INVENTORY_MS),
            );
        }
        if let Some(workers) = parse_u64(&lookup, "CONTINUE_SNAPSHOT_WORKERS") {
            policy.snapshot_workers =
                (workers as usize).clamp(MIN_SNAPSHOT_WORKERS, MAX_SNAPSHOT_WORKERS);
        }

        policy.normalize();
        policy
    }

    /// Enforce strict non-inversion invariants across every tier and hop.
    pub fn normalize(&mut self) {
        self.client_fast = self.client_fast.clamp(
            Duration::from_millis(MIN_CLIENT_FAST_MS),
            Duration::from_millis(MAX_CLIENT_FAST_MS),
        );
        self.client_control = self.client_control.clamp(
            Duration::from_millis(MIN_CLIENT_CONTROL_MS),
            Duration::from_millis(MAX_CLIENT_CONTROL_MS),
        );
        self.client_heavy = self.client_heavy.clamp(
            Duration::from_millis(MIN_CLIENT_HEAVY_MS),
            Duration::from_millis(MAX_CLIENT_HEAVY_MS),
        );
        if self.client_control < self.client_fast {
            self.client_control = self.client_fast;
        }
        if self.client_heavy < self.client_control {
            self.client_heavy = self.client_control;
        }

        // Server inner budgets always stay strictly below their corresponding client
        // budget with an explicit RTT/queueing margin so the server returns typed errors
        // before the client aborts the request.
        let fast_margin = Duration::from_secs(3);
        let max_server_fast = self
            .client_fast
            .saturating_sub(fast_margin)
            .max(Duration::from_secs(2));
        self.server_fast = self
            .server_fast
            .min(max_server_fast)
            .max(Duration::from_secs(2));

        let control_margin = Duration::from_secs(6);
        let max_server_control = self
            .client_control
            .saturating_sub(control_margin)
            .max(Duration::from_secs(4));
        self.server_control = self
            .server_control
            .min(max_server_control)
            .max(Duration::from_secs(4));

        let heavy_margin = Duration::from_secs(10);
        let max_server_heavy = self
            .client_heavy
            .saturating_sub(heavy_margin)
            .max(Duration::from_secs(10));
        self.server_heavy = self
            .server_heavy
            .min(max_server_heavy)
            .max(Duration::from_secs(10));

        self.server_git_discover = self
            .server_git_discover
            .min(self.server_heavy)
            .max(Duration::from_secs(5));
        self.server_skill_worker = self
            .server_skill_worker
            .min(self.server_heavy)
            .max(Duration::from_secs(8));

        // Peer outer waits are derived from `client_control` + pre-admission wait + margin
        // so neither read nor mutation peer queries can ever invert.
        self.peer_read_wait = self.peer_lock_wait + self.client_control + Duration::from_secs(6);
        self.peer_mutation_wait =
            self.peer_mutation_start + self.client_control + Duration::from_secs(8);
        self.cli_read_timeout = self.peer_read_wait + Duration::from_secs(8);
        self.cli_mutation_timeout = self.peer_mutation_wait + Duration::from_secs(10);

        // Snapshot budgets: synchronous summary stays strictly inside `server_heavy`,
        // while background async capture stays bounded by `snapshot_max`.
        self.snapshot_stall = self.snapshot_stall.clamp(
            Duration::from_millis(MIN_SNAPSHOT_STALL_MS),
            Duration::from_millis(MAX_SNAPSHOT_STALL_MS),
        );
        self.snapshot_max = self.snapshot_max.clamp(
            Duration::from_millis(MIN_SNAPSHOT_MAX_MS),
            Duration::from_millis(MAX_SNAPSHOT_MAX_MS),
        );
        let max_sync_snapshot = self
            .server_heavy
            .saturating_sub(Duration::from_secs(3))
            .max(Duration::from_secs(8));
        self.snapshot_sync_max = self
            .snapshot_sync_max
            .min(max_sync_snapshot)
            .max(Duration::from_secs(8));
        if self.snapshot_max < self.snapshot_sync_max {
            self.snapshot_max = self.snapshot_sync_max;
        }
        if self.snapshot_stall > self.snapshot_sync_max {
            self.snapshot_stall = self.snapshot_sync_max;
        }
        self.snapshot_inventory = self
            .snapshot_inventory
            .min(self.snapshot_sync_max)
            .max(Duration::from_secs(5));
        self.snapshot_workers = self
            .snapshot_workers
            .clamp(MIN_SNAPSHOT_WORKERS, MAX_SNAPSHOT_WORKERS);
    }

    /// Resolve the client-side RPC timeout for a semantic tier.
    pub fn client_timeout(&self, tier: RpcTier) -> Duration {
        match tier {
            RpcTier::Fast => self.client_fast,
            RpcTier::LongPoll { wait_ms } => {
                let wait = Duration::from_millis(wait_ms.min(MAX_LONG_POLL_WAIT_MS));
                (self.client_fast + wait).min(Duration::from_secs(90))
            }
            RpcTier::Control => self.client_control,
            RpcTier::HeavyIo => self.client_heavy,
        }
    }

    /// Resolve the client-side RPC timeout directly for a typed `Request`.
    pub fn client_timeout_for(&self, request: &Request) -> Duration {
        self.client_timeout(rpc_tier(request))
    }

    /// Combine two policies conservatively (taking the longer profile/budgets) when
    /// a singleton daemon serves multiple connected clients.
    pub fn max_with(self, other: Self) -> Self {
        let profile = if other.profile.scale_multiplier() > self.profile.scale_multiplier() {
            other.profile
        } else {
            self.profile
        };
        let mut merged = Self {
            profile,
            client_fast: self.client_fast.max(other.client_fast),
            client_control: self.client_control.max(other.client_control),
            client_heavy: self.client_heavy.max(other.client_heavy),
            server_fast: self.server_fast.max(other.server_fast),
            server_control: self.server_control.max(other.server_control),
            server_heavy: self.server_heavy.max(other.server_heavy),
            server_git_discover: self.server_git_discover.max(other.server_git_discover),
            server_skill_worker: self.server_skill_worker.max(other.server_skill_worker),
            peer_lock_wait: self.peer_lock_wait.max(other.peer_lock_wait),
            peer_mutation_start: self.peer_mutation_start.max(other.peer_mutation_start),
            peer_read_wait: self.peer_read_wait.max(other.peer_read_wait),
            peer_mutation_wait: self.peer_mutation_wait.max(other.peer_mutation_wait),
            cli_read_timeout: self.cli_read_timeout.max(other.cli_read_timeout),
            cli_mutation_timeout: self.cli_mutation_timeout.max(other.cli_mutation_timeout),
            snapshot_stall: self.snapshot_stall.max(other.snapshot_stall),
            snapshot_max: self.snapshot_max.max(other.snapshot_max),
            snapshot_sync_max: self.snapshot_sync_max.max(other.snapshot_sync_max),
            snapshot_inventory: self.snapshot_inventory.max(other.snapshot_inventory),
            snapshot_workers: self.snapshot_workers.max(other.snapshot_workers),
        };
        merged.normalize();
        merged
    }
}

fn parse_u64(lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<u64> {
    lookup(key)?.trim().parse::<u64>().ok().filter(|v| *v > 0)
}

fn parse_duration_ms(
    lookup: &impl Fn(&str) -> Option<String>,
    secs_key: &str,
    ms_key: &str,
) -> Option<u64> {
    if let Some(secs) = parse_u64(lookup, secs_key) {
        return Some(secs.saturating_mul(1_000));
    }
    parse_u64(lookup, ms_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn assert_invariants(p: &TimeoutPolicy) {
        assert!(p.server_fast < p.client_fast, "server_fast < client_fast");
        assert!(
            p.server_control < p.client_control,
            "server_control < client_control"
        );
        assert!(
            p.server_heavy < p.client_heavy,
            "server_heavy < client_heavy"
        );
        assert!(p.server_git_discover <= p.server_heavy);
        assert!(p.server_skill_worker <= p.server_heavy);
        assert!(
            p.peer_read_wait > p.peer_lock_wait + p.client_control,
            "peer read must exceed lock + client_control"
        );
        assert!(
            p.peer_mutation_wait > p.peer_mutation_start + p.client_control,
            "peer mutation must exceed start_budget + client_control"
        );
        assert!(p.cli_read_timeout > p.peer_read_wait);
        assert!(p.cli_mutation_timeout > p.peer_mutation_wait);
        assert!(p.snapshot_sync_max < p.server_heavy);
        assert!(p.snapshot_max >= p.snapshot_sync_max);
        assert!(p.snapshot_stall <= p.snapshot_sync_max);
        assert!(p.snapshot_inventory <= p.snapshot_sync_max);
        assert!((MIN_SNAPSHOT_WORKERS..=MAX_SNAPSHOT_WORKERS).contains(&p.snapshot_workers));
        assert!(
            p.client_timeout(RpcTier::LongPoll {
                wait_ms: MAX_LONG_POLL_WAIT_MS
            }) >= p.client_fast + Duration::from_millis(MAX_LONG_POLL_WAIT_MS)
                || p.client_fast + Duration::from_millis(MAX_LONG_POLL_WAIT_MS)
                    > Duration::from_secs(90)
        );
    }

    #[test]
    fn all_profiles_satisfy_non_inversion_invariants() {
        for profile in [
            TimeoutProfile::Standard,
            TimeoutProfile::SlowDisk,
            TimeoutProfile::HighLatency,
        ] {
            let policy = TimeoutPolicy::for_profile(profile);
            assert_invariants(&policy);
        }
        let std = TimeoutPolicy::for_profile(TimeoutProfile::Standard);
        let slow = TimeoutPolicy::for_profile(TimeoutProfile::SlowDisk);
        let high = TimeoutPolicy::for_profile(TimeoutProfile::HighLatency);
        assert_eq!(std.client_fast, Duration::from_secs(10));
        assert_eq!(std.client_control, Duration::from_secs(30));
        assert_eq!(std.client_heavy, Duration::from_secs(60));
        assert_eq!(std.server_heavy, Duration::from_secs(45));
        assert_eq!(std.snapshot_stall, Duration::from_secs(8));
        assert_eq!(std.snapshot_max, Duration::from_secs(60));
        assert!(slow.client_heavy > std.client_heavy);
        assert!(high.client_heavy > slow.client_heavy);
    }

    #[test]
    fn documented_secs_env_overrides_all_apply_and_preserve_invariants() {
        let env: HashMap<&str, &str> = HashMap::from([
            ("CONTINUE_TIMEOUT_FAST_SECS", "15"),
            ("CONTINUE_TIMEOUT_CONTROL_SECS", "45"),
            ("CONTINUE_TIMEOUT_HEAVY_SECS", "120"),
            ("CONTINUE_SNAPSHOT_STALL_SECS", "12"),
            ("CONTINUE_SNAPSHOT_MAX_SECS", "150"),
            ("CONTINUE_SNAPSHOT_SYNC_MAX_SECS", "75"),
            ("CONTINUE_SNAPSHOT_INVENTORY_SECS", "35"),
            ("CONTINUE_SNAPSHOT_WORKERS", "3"),
        ]);
        let policy = TimeoutPolicy::from_lookup(None, |k| env.get(k).map(|v| (*v).to_owned()));
        assert_eq!(policy.client_fast, Duration::from_secs(15));
        assert_eq!(policy.client_control, Duration::from_secs(45));
        assert_eq!(policy.client_heavy, Duration::from_secs(120));
        assert_eq!(policy.snapshot_stall, Duration::from_secs(12));
        assert_eq!(policy.snapshot_max, Duration::from_secs(150));
        assert_eq!(policy.snapshot_sync_max, Duration::from_secs(75));
        assert_eq!(policy.snapshot_inventory, Duration::from_secs(35));
        assert_eq!(policy.snapshot_workers, 3);
        assert_invariants(&policy);

        // Standalone SYNC_MAX and INVENTORY overrides also work under default Heavy budget.
        let snapshot_only: HashMap<&str, &str> = HashMap::from([
            ("CONTINUE_SNAPSHOT_SYNC_MAX_SECS", "30"),
            ("CONTINUE_SNAPSHOT_INVENTORY_SECS", "18"),
        ]);
        let sub =
            TimeoutPolicy::from_lookup(None, |k| snapshot_only.get(k).map(|v| (*v).to_owned()));
        assert_eq!(sub.snapshot_sync_max, Duration::from_secs(30));
        assert_eq!(sub.snapshot_inventory, Duration::from_secs(18));
        assert_invariants(&sub);
    }

    #[test]
    fn env_overrides_clamp_safely_and_never_invert() {
        let env: HashMap<&str, &str> = HashMap::from([
            ("CONTINUE_TIMEOUT_PROFILE", "slow_disk"),
            ("CONTINUE_TIMEOUT_SCALE", "99.0"),
            ("CONTINUE_TIMEOUT_FAST_MS", "500"),
            ("CONTINUE_TIMEOUT_HEAVY_MS", "9999999"),
            ("CONTINUE_SNAPSHOT_STALL_MS", "100"),
            ("CONTINUE_SNAPSHOT_MAX_MS", "9999999"),
            ("CONTINUE_SNAPSHOT_WORKERS", "128"),
        ]);
        let policy = TimeoutPolicy::from_lookup(None, |k| env.get(k).map(|v| (*v).to_owned()));
        assert_eq!(
            policy.client_fast,
            Duration::from_millis(MIN_CLIENT_FAST_MS)
        );
        assert_eq!(
            policy.client_heavy,
            Duration::from_millis(MAX_CLIENT_HEAVY_MS)
        );
        assert_eq!(
            policy.snapshot_stall,
            Duration::from_millis(MIN_SNAPSHOT_STALL_MS)
        );
        assert_eq!(
            policy.snapshot_max,
            Duration::from_millis(MAX_SNAPSHOT_MAX_MS)
        );
        assert_eq!(policy.snapshot_workers, MAX_SNAPSHOT_WORKERS);
        assert_invariants(&policy);
    }

    #[test]
    fn rpc_tier_classifies_long_poll_heavy_control_and_fast_accurately() {
        assert_eq!(rpc_tier(&Request::Projects), RpcTier::Fast);
        assert_eq!(
            rpc_tier(&Request::Hello {
                version: 1,
                timeout_profile: None,
            }),
            RpcTier::Control
        );
        assert_eq!(
            rpc_tier(&Request::PollSync {
                session_id: "s".into(),
                after: 0.0,
                ack_session_rev: None,
                ack_prediction_id: None,
                wait_ms: Some(10_000),
            }),
            RpcTier::LongPoll { wait_ms: 10_000 }
        );
        assert_eq!(
            rpc_tier(&Request::PollSync {
                session_id: "s".into(),
                after: 0.0,
                ack_session_rev: None,
                ack_prediction_id: None,
                wait_ms: Some(0),
            }),
            RpcTier::Fast
        );
        assert_eq!(
            rpc_tier(&Request::GitReview {
                project_id: "p".into(),
                repo_path: None,
                scope: crate::GitReviewScope::Worktree,
                base: None,
                ack_rev: None,
            }),
            RpcTier::HeavyIo
        );
        assert_eq!(
            rpc_tier(&Request::UndoTurnChanges {
                session_id: "s".into(),
                request_id: "r".into(),
            }),
            RpcTier::HeavyIo
        );
        let p = TimeoutPolicy::default();
        assert_eq!(
            p.client_timeout(RpcTier::LongPoll { wait_ms: 10_000 }),
            Duration::from_secs(20)
        );
    }
}
