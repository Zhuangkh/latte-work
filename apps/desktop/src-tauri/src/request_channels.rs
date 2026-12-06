//! Persistent, independent lanes for UI reads, Agent control and slow CLI metadata.
//! Identical routing for local and SSH hosts. No requests are retried here.
use latte_work_protocol::Request;
use std::{future::Future, sync::Arc};
use tokio::sync::{Mutex, OnceCell};

#[derive(Clone, Copy)]
pub enum Lane {
    Read,
    Control,
    Metadata,
    Peer,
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
        | Request::LastTurnChanges { .. }
        | Request::GitRepositories { .. }
        | Request::GitInfo { .. }
        | Request::GitCommits { .. }
        | Request::GitReview { .. }
        | Request::GitReviewDiff { .. }
        | Request::TerminalWorkdir { .. } => Lane::Metadata,
        _ => Lane::Read,
    }
}
pub struct Channels<C> {
    pub primary: Arc<Mutex<C>>,
    control: OnceCell<Arc<Mutex<C>>>,
    metadata: Mutex<Option<Arc<Mutex<C>>>>,
    peer: Mutex<Option<Arc<Mutex<C>>>>,
}
impl<C> Channels<C> {
    pub fn new(primary: Arc<Mutex<C>>) -> Self {
        Self {
            primary,
            control: OnceCell::new(),
            metadata: Mutex::new(None),
            peer: Mutex::new(None),
        }
    }
    #[cfg(test)]
    pub async fn client<F, Fut, E>(&self, lane: Lane, connect: F) -> Result<Arc<Mutex<C>>, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<C, E>>,
    {
        self.client_checked(lane, |_| true, connect).await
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
            Lane::Control => {
                return self
                    .control
                    .get_or_try_init(|| async { Ok(Arc::new(Mutex::new(connect().await?))) })
                    .await
                    .cloned();
            }
            Lane::Metadata => &self.metadata,
            Lane::Peer => &self.peer,
        };
        let mut guard = slot.lock().await;
        if let Some(existing) = guard.as_ref()
            && healthy(&*existing.lock().await)
        {
            return Ok(existing.clone());
        }
        let fresh = Arc::new(Mutex::new(connect().await?));
        *guard = Some(fresh.clone());
        Ok(fresh)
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
}
