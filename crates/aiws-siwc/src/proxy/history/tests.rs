use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::*;

// One thread shared by the loopback proxies in a test.
#[derive(Default)]
pub(crate) struct TestHistory {
    snapshot: Mutex<Option<Snapshot>>,
    unavailable: bool,
}

struct Snapshot {
    head: ThreadCursor,
    owner: Option<String>,
    data: Vec<u8>,
}

impl TestHistory {
    pub(crate) fn unavailable() -> Self {
        Self {
            unavailable: true,
            ..Self::default()
        }
    }
}

impl ThreadStore for TestHistory {
    fn claim<'a>(
        &'a self,
        cursor: &'a ThreadCursor,
    ) -> BoxFuture<'a, Result<Vec<u8>, ThreadError>> {
        Box::pin(async move {
            let previous = cursor.previous().expect("continuation");
            let mut snapshot = self.snapshot.lock().await;
            let saved = snapshot.as_mut().ok_or(ThreadError::Missing)?;
            if saved.head.previous() == Some(previous) {
                return Err(ThreadError::Advanced);
            }
            if saved.head.id() != previous {
                return Err(ThreadError::Missing);
            }
            if saved.owner.is_some() {
                return Err(ThreadError::Busy);
            }
            saved.owner = Some(cursor.id().into());
            Ok(saved.data.clone())
        })
    }

    fn commit<'a>(
        &'a self,
        cursor: &'a ThreadCursor,
        data: Option<Vec<u8>>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if self.unavailable {
                return false;
            }
            let mut snapshot = self.snapshot.lock().await;
            if let Some(previous) = cursor.previous() {
                let saved = snapshot.as_ref().expect("claimed snapshot");
                assert_eq!(saved.head.id(), previous);
                assert_eq!(saved.owner.as_deref(), Some(cursor.id()));
            }
            // Lambda leaves the old head claimed until expiry if it cannot publish.
            let Some(data) = data else {
                return false;
            };
            *snapshot = Some(Snapshot {
                head: cursor.clone(),
                owner: None,
                data,
            });
            true
        })
    }

    fn release<'a>(&'a self, cursor: &'a ThreadCursor) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut snapshot = self.snapshot.lock().await;
            if let Some(saved) = snapshot.as_mut()
                && saved.owner.as_deref() == Some(cursor.id())
            {
                saved.owner = None;
            }
        })
    }
}

#[test]
fn bounds_both_sides_of_zstd_history_storage() -> Result<()> {
    let snapshot = json!({"input":[{"role":"user", "content":"hello".repeat(2000)}]});
    let data = encode(&snapshot)?;
    assert!(data.len() < serde_json::to_vec(&snapshot)?.len());
    assert_eq!(decode::<Value>(&data)?, snapshot);
    assert!(decode::<Value>(&data[..data.len() - 1]).is_err());
    assert!(decode::<Value>(b"not a zstd frame").is_err());
    let oversized = "x".repeat(ThreadCursor::MAX_BYTES);
    assert!(encode(&oversized).is_err());
    let compressed = zstd::bulk::compress(&serde_json::to_vec(&oversized)?, 3)?;
    assert!(decode::<String>(&compressed).is_err());
    Ok(())
}

#[tokio::test]
async fn oversized_completions_spend_the_claim_without_publishing_a_successor() {
    let store = Arc::new(TestHistory::default());
    let turn = Turn::create(store.clone());
    let first = turn.id().to_owned();
    turn.commit(json!("first")).await;
    let (next, _) = Turn::resume::<Value>(store.clone(), &first)
        .await
        .expect("first turn");
    let second = next.id().to_owned();
    next.commit("x".repeat(ThreadCursor::MAX_BYTES)).await;
    assert_eq!(
        Turn::resume::<Value>(store.clone(), &first).await.err(),
        Some(ThreadError::Busy)
    );
    assert_eq!(
        Turn::resume::<Value>(store, &second).await.err(),
        Some(ThreadError::Missing)
    );
}
