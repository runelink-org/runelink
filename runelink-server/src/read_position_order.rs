//! Orders writes of read positions with what removes them: leaving a thread,
//! or the end of a membership, thread, or channel. Clients then never hear of
//! a position after hearing that it is gone.
//!
//! Writes share a lock from before the write until the update for clients is
//! queued, and a removal holds it alone until its own update is. It is never
//! held while waiting on another host.
//!
//! After a removal, the database refuses positions without a membership or a
//! local text channel. It doesn't know other hosts' threads and channels, so
//! writes there also check for deletions since before they asked the host
//! about the text channel.

use std::sync::Arc;

use runelink_types::{host::Host, read_position::OwnedReadPosition};
use tokio::sync::{
    RwLock, RwLockReadGuard, RwLockWriteGuard,
    broadcast::{self, error::TryRecvError},
};
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};

/// How many deletions are kept for writes that are waiting on another host.
const DELETIONS_CAPACITY: usize = 1024;

#[derive(Clone, Debug)]
pub struct ReadPositionOrder {
    lock: Arc<RwLock<()>>,
    deletions: broadcast::Sender<(Host, Uuid)>,
}

/// The threads and channels that other hosts deleted since this was created.
pub struct RemoteDeletions(broadcast::Receiver<(Host, Uuid)>);

impl ReadPositionOrder {
    pub fn new() -> Self {
        Self {
            lock: Arc::default(),
            deletions: broadcast::channel(DELETIONS_CAPACITY).0,
        }
    }

    /// Watch for deletions, from before asking a text channel's host about it.
    pub fn watch_deletions(&self) -> RemoteDeletions {
        RemoteDeletions(self.deletions.subscribe())
    }

    /// Hold off removals while writing a position and queuing its update.
    /// Fails if its thread or channel was deleted since `deletions` started.
    pub async fn write(
        &self,
        RemoteDeletions(mut deletions): RemoteDeletions,
        position: &OwnedReadPosition,
    ) -> ApiResult<RwLockReadGuard<'_, ()>> {
        let guard = self.lock.read().await;
        let host = &position.read_position.text_channel_ref.host;
        let ids = [
            position.channel_id.map(|id| id.as_uuid()),
            position.thread_id.map(|id| id.as_uuid()),
        ];
        loop {
            match deletions.try_recv() {
                Ok((deleted_host, id)) => {
                    if deleted_host == *host && ids.contains(&Some(id)) {
                        return Err(ApiError::NotFound);
                    }
                }
                Err(TryRecvError::Lagged(_)) => {
                    return Err(ApiError::Conflict(
                        "Too much was deleted meanwhile, so try again".into(),
                    ));
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => {
                    return Ok(guard);
                }
            }
        }
    }

    /// Hold off writes until clients are told about a removal.
    pub async fn remove(&self) -> RwLockWriteGuard<'_, ()> {
        self.lock.write().await
    }

    /// Like [`Self::remove`], for a thread or channel that `host` deleted.
    pub async fn remove_remote(
        &self,
        host: &Host,
        id: Uuid,
    ) -> RwLockWriteGuard<'_, ()> {
        let guard = self.lock.write().await;
        // Fails when no write is watching
        let _ = self.deletions.send((host.clone(), id));
        guard
    }
}
