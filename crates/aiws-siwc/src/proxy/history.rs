//! Standalone Redis history and shared message thread lifecycle.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    ClientAuth,
    auth::REDIS_URL,
    redis_store::{self, query},
};

#[cfg(test)]
mod tests;
mod turn;

pub(crate) use turn::Turn;
pub use turn::{ThreadCursor, ThreadError, ThreadStore};

const URL: &str = "AIWS_SIWC_HISTORY_REDIS_URL";
const SHARED: &str = "AIWS_SIWC_HISTORY_USE_SHARED_REDIS";
const BUDGET: &str = "AIWS_SIWC_HISTORY_MAX_BYTES";
pub(super) const SETTINGS: [&str; 3] = [URL, SHARED, BUDGET];
const DEFAULT_BUDGET: u64 = 200 * 1024 * 1024;
// Account for the hash, cursor, claim and index even for tiny snapshots.
const ENTRY_OVERHEAD: u64 = 2048;

// Keep just the latest snapshot. A claim neither consumes the cursor nor extends
// retention. Its owner is the random ID of the prospective next turn.
const CLAIM: &str = r"
local head = redis.call('HGET', KEYS[1], 'head')
if not head then return {'missing', ''} end
if head ~= ARGV[1] then
    if redis.call('HGET', KEYS[1], 'parent') == ARGV[1] then return {'advanced', ''} end
    return {'missing', ''}
end
if redis.call('HGET', KEYS[1], 'owner') then return {'busy', ''} end
if redis.call('HSTRLEN', KEYS[1], 'data') > tonumber(ARGV[3]) then return {'missing', ''} end
redis.call('HSET', KEYS[1], 'owner', ARGV[2])
return {'ok', redis.call('HGET', KEYS[1], 'data')}
";

const COMMIT: &str = include_str!("history/commit.lua");

const RELEASE: &str = r"
if redis.call('HGET', KEYS[1], 'owner') ~= ARGV[1] then return 0 end
return redis.call('HDEL', KEYS[1], 'owner')
";

#[derive(Clone)]
struct Budget {
    limit: u64,
    index: String,
}

#[derive(Clone)]
pub(super) struct Store {
    client: redis::Client,
    scope: Sha256,
    budget: Option<Budget>,
}

impl Store {
    pub fn from_settings(
        settings: &BTreeMap<String, String>,
        auth: &ClientAuth,
    ) -> Result<Option<Self>> {
        let setting = |key: &str| {
            settings
                .get(key)
                .map(String::as_str)
                .filter(|v| !v.is_empty())
        };
        let shared = setting(SHARED)
            .unwrap_or("false")
            .parse::<bool>()
            .with_context(|| format!("{SHARED} must be true or false"))?;
        let (name, url, default_budget) = if let Some(url) = setting(URL) {
            (URL, url, None)
        } else if shared {
            // load_process_settings already resolved REDIS_URL and its KV_URL fallback.
            let url = setting(REDIS_URL).context("Shared history requires REDIS_URL or KV_URL")?;
            (REDIS_URL, url, Some(DEFAULT_BUDGET))
        } else {
            return Ok(None);
        };
        let limit = if let Some(value) = setting(BUDGET) {
            let bytes = value
                .parse::<u64>()
                .with_context(|| format!("Invalid {BUDGET}"))?;
            // Redis Lua uses doubles for integer arithmetic.
            ensure!(
                bytes > 0 && bytes < (1 << 53),
                "{BUDGET} must be a positive byte count below 2^53"
            );
            Some(bytes)
        } else {
            default_budget
        };
        let mut scope = Sha256::new();
        match auth {
            ClientAuth::Gateway => anyhow::bail!("Gateway history requires per-client isolation"),
            ClientAuth::ApiKey(key) => scope.update(key.0.as_bytes()),
            ClientAuth::LoopbackWithoutKey => scope.update(Uuid::new_v4().as_bytes()),
        }
        Ok(Some(Self {
            client: redis_store::client(url, name)?,
            scope,
            budget: limit.map(|limit| Budget {
                limit,
                index: "aiws-siwc:history:{budget-v1}".into(),
            }),
        }))
    }

    #[cfg(test)]
    pub fn new(url: &str, auth: &ClientAuth) -> Result<Self> {
        Self::from_settings(&BTreeMap::from([(URL.into(), url.into())]), auth)?
            .context("Missing test history URL")
    }

    fn key(&self, cursor: &ThreadCursor) -> String {
        let digest = self
            .scope
            .clone()
            .chain_update(cursor.thread.as_bytes())
            .finalize();
        match &self.budget {
            Some(budget) => format!("{}:thread:{digest:x}", budget.index),
            None => format!("aiws-siwc:history:v1:{digest:x}"),
        }
    }
}

impl ThreadStore for Store {
    fn claim<'a>(
        &'a self,
        cursor: &'a ThreadCursor,
    ) -> BoxFuture<'a, Result<Vec<u8>, ThreadError>> {
        Box::pin(async move {
            let (status, data): (String, Vec<u8>) = query(
                &self.client,
                redis::cmd("EVAL")
                    .arg(CLAIM)
                    .arg(1)
                    .arg(self.key(cursor))
                    .arg(cursor.previous().ok_or(ThreadError::Missing)?)
                    .arg(cursor.id())
                    .arg(ThreadCursor::MAX_BYTES),
            )
            .await
            .map_err(|_| {
                tracing::warn!("History read failed; requesting full replay");
                ThreadError::Missing
            })?;
            match status.as_str() {
                "advanced" => Err(ThreadError::Advanced),
                "busy" => Err(ThreadError::Busy),
                "ok" => Ok(data),
                _ => Err(ThreadError::Missing),
            }
        })
    }

    fn commit<'a>(
        &'a self,
        cursor: &'a ThreadCursor,
        data: Option<Vec<u8>>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let data = data.filter(|bytes| {
                self.budget
                    .as_ref()
                    .is_none_or(|budget| bytes.len() as u64 + ENTRY_OVERHEAD <= budget.limit)
            });
            let operation = if cursor.previous().is_some() {
                "continue"
            } else if data.is_some() {
                "create"
            } else {
                return false;
            };
            let mut commit = redis::cmd("EVAL");
            commit.arg(COMMIT);
            if let Some(budget) = &self.budget {
                commit
                    .arg(3)
                    .arg(self.key(cursor))
                    .arg(&budget.index)
                    .arg(format!("{}:recent", budget.index));
            } else {
                commit.arg(1).arg(self.key(cursor));
            }
            commit
                .arg(operation)
                .arg(cursor.id())
                .arg(data.unwrap_or_default())
                .arg(ThreadCursor::TTL_SECONDS);
            if let Some(budget) = &self.budget {
                commit.arg(budget.limit).arg(ENTRY_OVERHEAD);
            }
            query(&self.client, &commit).await.unwrap_or(false)
        })
    }

    fn release<'a>(&'a self, cursor: &'a ThreadCursor) -> BoxFuture<'a, ()> {
        Box::pin(async move { release(&self.client, &self.key(cursor), cursor.id()).await })
    }
}

async fn release(client: &redis::Client, key: &str, id: &str) {
    let _: Result<bool> = query(
        client,
        redis::cmd("EVAL").arg(RELEASE).arg(1).arg(key).arg(id),
    )
    .await;
}
