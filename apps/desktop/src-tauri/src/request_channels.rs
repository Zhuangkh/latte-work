//! Persistent, independent lanes for UI reads, Agent control and slow CLI metadata.
//! Identical routing for local and SSH hosts. No requests are retried here.
use latte_work_protocol::Request;
use std::{future::Future, sync::Arc};
use tokio::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Read,
    Control,
    Metadata,
    Peer,
    Sync,
}
impl Lane {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Control => "control",
            Self::Metadata => "metadata",
            Self::Peer => "peer",
            Self::Sync => "sync",
        }
    }
}
pub fn lane(request: &Request) -> Lane {
    match request {
        Request::OpenAgentSession { .. }
        | Request::CloseAgentSession { .. }
        | Request::ConfirmSideWritesEnded { .. }
        | Request::ConfirmAgentClosed { .. }
        | Request::ArchiveSession { archived: true, .. }
        | Request::UpdateProject { .. }
        | Request::DeliverPeerSessionNotice { .. }
        | Request::DeliverPeerSessionMessage { .. }
        | Request::WatchPeerSession { .. }
        | Request::UndoTurnChanges { .. }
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
        | Request::Cancel { .. } => Lane::Control,
        Request::Skills { .. }
        | Request::SkillDetail { .. }
        | Request::SetSkillState { .. }
        | Request::InstallSkill { .. }
        | Request::ImportSkillFiles { .. }
        | Request::SkillInfo { .. }
        | Request::AgentCommands { .. }
        | Request::AgentPermissions { .. }
        | Request::Models { .. }
        | Request::ModelsForProvider { .. }
        | Request::ReadFile { .. }
        | Request::StagePeerSessionSnapshots { .. }
        | Request::LocalSessionCatalog { .. }
        | Request::LocalSessionOverview { .. }
        | Request::LocalSessionTurnDetail { .. }
        | Request::LocalSessionSearch { .. }
        | Request::LocalSessionSnapshot { .. }
        | Request::LocalSessionLiveStatus { .. }
        | Request::SubagentTranscript { .. }
        | Request::Diff { .. }
        | Request::Changes { .. }
        | Request::ChangeDiff { .. }
        | Request::ChangeSummary { .. }
        | Request::TurnChangeSummary { .. }
        | Request::TaskChangeDiff { .. }
        | Request::TurnChangeDiff { .. }
        | Request::LastTurnChanges { .. }
        | Request::PreviewChange { .. }
        | Request::PreviewSource { .. }
        | Request::PreviewMessageImage { .. }
        | Request::GitRepositories { .. }
        | Request::GitInfo { .. }
        | Request::GitCommits { .. }
        | Request::GitReview { .. }
        | Request::GitReviewDiff { .. }
        | Request::TerminalWorkdir { .. } => Lane::Metadata,
        Request::SyncSessionStates { .. }
        | Request::SubscribeHost { .. }
        | Request::SetFocusSession { .. } => Lane::Sync,
        _ => Lane::Read,
    }
}
struct LaneSlot<C> {
    init_lock: Mutex<()>,
    slot: Mutex<Option<Arc<Mutex<C>>>>,
}
impl<C> Default for LaneSlot<C> {
    fn default() -> Self {
        Self {
            init_lock: Mutex::new(()),
            slot: Mutex::new(None),
        }
    }
}
impl<C> LaneSlot<C> {
    #[cfg(test)]
    async fn get_or_try_init<F, Fut, E>(&self, connect: F) -> Result<Arc<Mutex<C>>, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<C, E>>,
    {
        if let Some(existing) = self.slot.lock().await.clone() {
            return Ok(existing);
        }
        let _guard = self.init_lock.lock().await;
        if let Some(existing) = self.slot.lock().await.clone() {
            return Ok(existing);
        }
        let client = Arc::new(Mutex::new(connect().await?));
        *self.slot.lock().await = Some(client.clone());
        Ok(client)
    }
    async fn get_or_try_init_checked<F, Fut, E, H>(
        &self,
        healthy: H,
        connect: F,
    ) -> Result<Arc<Mutex<C>>, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<C, E>>,
        H: Fn(&C) -> bool,
    {
        if let Some(existing) = self.slot.lock().await.clone()
            && healthy(&*existing.lock().await)
        {
            return Ok(existing);
        }
        let _guard = self.init_lock.lock().await;
        if let Some(existing) = self.slot.lock().await.clone()
            && healthy(&*existing.lock().await)
        {
            return Ok(existing);
        }
        let client = Arc::new(Mutex::new(connect().await?));
        *self.slot.lock().await = Some(client.clone());
        Ok(client)
    }
    async fn evict(&self, failed: &Arc<Mutex<C>>) -> bool {
        let mut slot = self.slot.lock().await;
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, failed))
        {
            *slot = None;
            return true;
        }
        false
    }
}
pub struct Channels<C> {
    pub primary: Arc<Mutex<C>>,
    mux_template: Option<C>,
    control: LaneSlot<C>,
    metadata: LaneSlot<C>,
    peer: LaneSlot<C>,
    sync: LaneSlot<C>,
}
impl<C> Channels<C> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(primary: Arc<Mutex<C>>) -> Self {
        Self::new_with_mux(primary, None)
    }
    pub fn new_with_mux(primary: Arc<Mutex<C>>, mux_template: Option<C>) -> Self {
        Self {
            primary,
            mux_template,
            control: LaneSlot::default(),
            metadata: LaneSlot::default(),
            peer: LaneSlot::default(),
            sync: LaneSlot::default(),
        }
    }
    pub fn multiplexed_template(&self) -> Option<&C> {
        self.mux_template.as_ref()
    }
    #[cfg(test)]
    pub async fn client<F, Fut, E>(&self, lane: Lane, connect: F) -> Result<Arc<Mutex<C>>, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<C, E>>,
    {
        let slot = match lane {
            Lane::Read => return Ok(self.primary.clone()),
            Lane::Control => &self.control,
            Lane::Metadata => &self.metadata,
            Lane::Peer => &self.peer,
            Lane::Sync => &self.sync,
        };
        slot.get_or_try_init(connect).await
    }
    pub async fn client_checked<F, Fut, E, H>(
        &self,
        lane: Lane,
        healthy: H,
        connect: F,
    ) -> Result<Arc<Mutex<C>>, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<C, E>>,
        H: Fn(&C) -> bool,
    {
        let slot = match lane {
            Lane::Read => return Ok(self.primary.clone()),
            Lane::Control => &self.control,
            Lane::Metadata => &self.metadata,
            Lane::Peer => &self.peer,
            Lane::Sync => &self.sync,
        };
        slot.get_or_try_init_checked(healthy, connect).await
    }
    pub async fn evict_lane(&self, lane: Lane, failed: &Arc<Mutex<C>>) -> bool {
        match lane {
            Lane::Read => false,
            Lane::Control => self.control.evict(failed).await,
            Lane::Metadata => self.metadata.evict(failed).await,
            Lane::Peer => self.peer.evict(failed).await,
            Lane::Sync => self.sync.evict(failed).await,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    #[test]
    fn provider_model_reads_use_metadata_lane() {
        let request = Request::ModelsForProvider {
            environment: Default::default(),
            agent: "traex".into(),
            model: None,
            project_id: None,
            provider: None,
        };
        assert!(matches!(lane(&request), Lane::Metadata));
        let update = Request::UpdateProject {
            project_id: "p1".into(),
            name: "Project".into(),
            path: "/tmp/project".into(),
        };
        assert!(matches!(lane(&update), Lane::Control));
    }
    #[tokio::test]
    async fn slow_control_does_not_block_history_or_metadata_and_connections_are_reused() {
        let primary = Arc::new(Mutex::new(0_u8));
        let channels = Channels::new(primary.clone());
        let connects = AtomicUsize::new(0);
        let connect = || async {
            connects.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok::<_, ()>(1_u8)
        };
        let (a, b, read, metadata) = tokio::join!(
            channels.client(Lane::Control, connect),
            channels.client(Lane::Control, connect),
            async {
                tokio::time::timeout(
                    Duration::from_millis(20),
                    channels.client(Lane::Read, connect),
                )
                .await
                .unwrap()
                .unwrap()
            },
            channels.client(Lane::Metadata, || async { Ok::<_, ()>(2) })
        );
        let a = a.unwrap();
        assert!(Arc::ptr_eq(&a, &b.unwrap()));
        assert!(Arc::ptr_eq(&primary, &read));
        assert!(!Arc::ptr_eq(&a, &metadata.unwrap()));
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        let held = a.lock().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(20), read.lock())
                .await
                .is_ok()
        );
        drop(held);
        assert!(Arc::ptr_eq(
            &a,
            &channels.client(Lane::Control, connect).await.unwrap()
        ));
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn failed_initialization_is_not_cached_and_new_primary_gets_new_lanes() {
        let primary = Arc::new(Mutex::new(0));
        let channels = Channels::new(primary);
        assert!(
            channels
                .client(Lane::Control, || async { Err::<u8, _>(()) })
                .await
                .is_err()
        );
        let old = channels
            .client(Lane::Control, || async { Ok::<_, ()>(1) })
            .await
            .unwrap();
        let replacement = Channels::new(Arc::new(Mutex::new(2)));
        let new = replacement
            .client(Lane::Control, || async { Ok::<_, ()>(3) })
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&old, &new));
    }
    #[tokio::test]
    async fn snapshot_staging_uses_metadata_and_peer_lane_self_heals_broken_connections() {
        assert!(matches!(
            lane(&Request::StagePeerSessionSnapshots {
                snapshots: Vec::new(),
            }),
            Lane::Metadata
        ));
        let channels = Channels::new(Arc::new(Mutex::new((0_u8, false))));
        let meta = channels
            .client_checked(
                Lane::Metadata,
                |(_, broken)| !*broken,
                || async { Ok::<_, ()>((1, false)) },
            )
            .await
            .unwrap();
        let peer_1 = channels
            .client_checked(
                Lane::Peer,
                |(_, broken)| !*broken,
                || async { Ok::<_, ()>((2, false)) },
            )
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&meta, &peer_1));
        peer_1.lock().await.1 = true;
        let peer_2 = channels
            .client_checked(
                Lane::Peer,
                |(_, broken)| !*broken,
                || async { Ok::<_, ()>((3, false)) },
            )
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&peer_1, &peer_2));
        assert!(Arc::ptr_eq(
            &meta,
            &channels
                .client_checked(
                    Lane::Metadata,
                    |(_, broken)| !*broken,
                    || async { Ok::<_, ()>((4, false)) }
                )
                .await
                .unwrap()
        ));
    }
    #[tokio::test]
    async fn heavy_change_summary_uses_metadata_and_broken_aux_lane_evicts_cleanly() {
        assert_eq!(
            lane(&Request::ChangeSummary {
                project_id: "p1".into(),
                session_id: Some("s1".into()),
                path: None,
                offset: None,
                ack_rev: None,
            }),
            Lane::Metadata
        );
        assert_eq!(
            lane(&Request::TurnChangeSummary {
                session_id: "s1".into(),
                request_id: "r1".into(),
                path: None,
                offset: None,
            }),
            Lane::Metadata
        );
        assert_eq!(
            lane(&Request::TaskChangeDiff {
                session_id: "s1".into(),
                path: "a.rs".into(),
            }),
            Lane::Metadata
        );
        assert_eq!(
            lane(&Request::SyncSessionStates {
                server_id: "srv-1".into(),
                after_state_seq: 0,
                after_runtime_seq: None,
                wait_ms: Some(15_000),
                active_session_id: None,
            }),
            Lane::Sync
        );
        assert_eq!(
            lane(&Request::SubscribeHost {
                server_id: "srv-1".into(),
                after_state_seq: 0,
                after_runtime_seq: None,
            }),
            Lane::Sync
        );
        assert_eq!(
            lane(&Request::SetFocusSession {
                session_id: Some("s1".into()),
                after_seq: Some(0.0),
            }),
            Lane::Sync
        );

        let primary = Arc::new(Mutex::new(0_u8));
        let channels = Channels::new(primary.clone());
        let connects = AtomicUsize::new(0);
        let first = channels
            .client(Lane::Metadata, || async {
                Ok::<_, ()>(connects.fetch_add(1, Ordering::SeqCst) as u8 + 1)
            })
            .await
            .unwrap();
        assert_eq!(*first.lock().await, 1);
        assert!(channels.evict_lane(Lane::Metadata, &first).await);
        // Evicting primary is a no-op; evicting stale arc is a no-op.
        assert!(!channels.evict_lane(Lane::Read, &primary).await);
        assert!(!channels.evict_lane(Lane::Metadata, &first).await);
        let second = channels
            .client(Lane::Metadata, || async {
                Ok::<_, ()>(connects.fetch_add(1, Ordering::SeqCst) as u8 + 1)
            })
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(*second.lock().await, 2);
    }
    #[tokio::test]
    async fn multiplexed_template_is_accessible_while_primary_mutex_is_held() {
        let primary = Arc::new(Mutex::new(10_u8));
        let channels = Channels::new_with_mux(primary.clone(), Some(99_u8));
        let _primary_held = primary.lock().await;
        // Reading mux_template never acquires primary's lock.
        assert_eq!(channels.multiplexed_template(), Some(&99_u8));
    }
}
