//! Single-use cursors over short-lived, compressed conversation snapshots.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use futures_util::future::BoxFuture;
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

/// Why a continuation cannot be used. Never expose storage errors to the client.
#[derive(Debug, PartialEq, Eq)]
pub enum ThreadError {
    /// Unavailable, expired, unknown, or owned by another principal.
    Missing,
    /// The previous turn has already been continued.
    Advanced,
    /// Another request is continuing this turn.
    Busy,
}

/// A proxy-generated turn ID and its validated predecessor, if any.
#[derive(Clone)]
pub struct ThreadCursor {
    pub(super) thread: Uuid,
    id: String,
    previous: Option<String>,
}

impl ThreadCursor {
    /// Maximum size of either the compressed or uncompressed snapshot.
    pub const MAX_BYTES: usize = 8 * 1024 * 1024;
    /// Retain a cursor for one hour after a successful commit.
    pub const TTL_SECONDS: u64 = 3600;

    fn new(thread: Uuid, previous: Option<String>) -> Self {
        Self {
            thread,
            id: format!("{}_{}", thread.simple(), Uuid::new_v4().simple()),
            previous,
        }
    }

    /// Start a new thread with an independent, random ID.
    pub fn create() -> Self {
        Self::new(Uuid::new_v4(), None)
    }

    /// Validate a previous message ID before using it as a storage key.
    pub fn continuation(previous: &str) -> Result<Self, ThreadError> {
        let (thread, step) = previous.split_once('_').ok_or(ThreadError::Missing)?;
        let thread = Uuid::parse_str(thread).map_err(|_| ThreadError::Missing)?;
        let step = Uuid::parse_str(step).map_err(|_| ThreadError::Missing)?;
        if previous != format!("{}_{}", thread.simple(), step.simple()) {
            return Err(ThreadError::Missing);
        }
        Ok(Self::new(thread, Some(previous.to_owned())))
    }

    /// Stable identifier for the sequence of turns within this principal's scope.
    pub fn thread_id(&self) -> String {
        self.thread.simple().to_string()
    }

    /// Unique claim owner and prospective head of this thread.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Cursor being consumed, absent when creating a thread.
    pub fn previous(&self) -> Option<&str> {
        self.previous.as_deref()
    }
}

/// History for one authenticated principal. A trusted gateway can install an
/// `Arc<dyn ThreadStore>` in request extensions for the Messages endpoint.
pub trait ThreadStore: Send + Sync {
    /// Exclusively claim an unexpired head and load its bounded compressed bytes.
    /// On error no claim should remain. Never trust a client-supplied storage key.
    fn claim<'a>(&'a self, cursor: &'a ThreadCursor)
    -> BoxFuture<'a, Result<Vec<u8>, ThreadError>>;

    /// Atomically publish a new head, checking ownership on continuation. An
    /// absent snapshot spends the claim without publishing a successor.
    fn commit<'a>(&'a self, cursor: &'a ThreadCursor, data: Option<Vec<u8>>)
    -> BoxFuture<'a, bool>;

    /// Release only this cursor's claim after a failed or interrupted request.
    fn release<'a>(&'a self, cursor: &'a ThreadCursor) -> BoxFuture<'a, ()>;
}

pub(crate) struct Turn {
    store: Arc<dyn ThreadStore>,
    pub(super) cursor: ThreadCursor,
    claimed: bool,
}

impl Turn {
    pub fn create(store: Arc<dyn ThreadStore>) -> Self {
        Self {
            store,
            cursor: ThreadCursor::create(),
            claimed: false,
        }
    }

    pub async fn resume<T: DeserializeOwned + Send + 'static>(
        store: Arc<dyn ThreadStore>,
        previous: &str,
    ) -> Result<(Self, T), ThreadError> {
        let mut turn = Self {
            store,
            cursor: ThreadCursor::continuation(previous)?,
            // A disconnect can also happen while fetching a claimed snapshot.
            claimed: true,
        };
        let data = match turn.store.claim(&turn.cursor).await {
            Ok(data) => data,
            Err(error) => {
                turn.claimed = false;
                return Err(error);
            }
        };
        match tokio::task::spawn_blocking(move || decode(&data)).await {
            Ok(Ok(history)) => Ok((turn, history)),
            _ => {
                turn.release().await;
                Err(ThreadError::Missing)
            }
        }
    }

    pub fn id(&self) -> &str {
        self.cursor.id()
    }

    pub async fn commit<T: Serialize + Send + 'static>(mut self, history: T) {
        // Once inference succeeds the old cursor is spent, even on a cache failure.
        self.claimed = false;
        let data = match tokio::task::spawn_blocking(move || encode(&history)).await {
            Ok(Ok(data)) => Some(data),
            _ => {
                tracing::warn!("History snapshot too large or could not be encoded");
                if self.cursor.previous.is_none() {
                    return;
                }
                None
            }
        };
        if !self.store.commit(&self.cursor, data).await {
            tracing::warn!("History snapshot not saved; next turn will require full replay");
        }
    }

    pub async fn release(mut self) {
        if self.claimed {
            self.store.release(&self.cursor).await;
            self.claimed = false;
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // If the runtime stops before cleanup, the claim expires with the snapshot.
        if self.claimed
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (store, cursor) = (self.store.clone(), self.cursor.clone());
            runtime.spawn(async move { store.release(&cursor).await });
        }
    }
}

pub(super) fn encode(history: &impl Serialize) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(history)?;
    ensure!(
        json.len() <= ThreadCursor::MAX_BYTES,
        "History exceeds the size limit"
    );
    let data = zstd::bulk::compress(&json, 3)?;
    ensure!(
        data.len() <= ThreadCursor::MAX_BYTES,
        "Compressed history exceeds the size limit"
    );
    Ok(data)
}

pub(super) fn decode<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    let size = zstd::zstd_safe::get_frame_content_size(data)
        .ok()
        .flatten()
        .context("Missing history frame size")?;
    ensure!(
        size <= ThreadCursor::MAX_BYTES as u64,
        "History exceeds the size limit"
    );
    let json = zstd::bulk::decompress(data, size as usize)?;
    Ok(serde_json::from_slice(&json)?)
}
