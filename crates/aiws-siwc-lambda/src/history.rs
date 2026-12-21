//! DynamoDB owns the single-use cursor. S3 stores only immutable, scoped snapshots.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aiws_siwc::{ThreadCursor, ThreadError, ThreadStore};
use anyhow::{Result, bail};
use aws_sdk_dynamodb::{
    operation::update_item::{UpdateItemError, builders::UpdateItemFluentBuilder},
    types::{
        AttributeValue::{N, S},
        ReturnValuesOnConditionCheckFailure,
    },
};
use futures_util::future::BoxFuture;
use tokio::time::timeout;

#[cfg(test)]
mod tests;

// Don't let storage retries stall the first event or message_stop indefinitely.
const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct History {
    db: aws_sdk_dynamodb::Client,
    s3: aws_sdk_s3::Client,
    table: String,
    bucket: String,
}

impl History {
    pub fn configured(config: &aws_config::SdkConfig) -> Result<Option<Arc<Self>>> {
        use std::env::{VarError::NotPresent, var};
        match (
            var("AIWS_SIWC_HISTORY_TABLE"),
            var("AIWS_SIWC_HISTORY_BUCKET"),
        ) {
            // A release must still work on an older, stateless Lambda configuration.
            (Err(NotPresent), Err(NotPresent)) => Ok(None),
            (Ok(table), Ok(bucket)) if !table.is_empty() && !bucket.is_empty() => {
                Ok(Some(Arc::new(Self {
                    db: aws_sdk_dynamodb::Client::new(config),
                    s3: aws_sdk_s3::Client::new(config),
                    table,
                    bucket,
                })))
            }
            _ => bail!("Configure both the SIWC history table and bucket, or neither"),
        }
    }

    pub fn scoped(self: &Arc<Self>, principal: String) -> Arc<dyn ThreadStore> {
        Arc::new(Scoped {
            history: self.clone(),
            principal,
        })
    }
}

struct Scoped {
    history: Arc<History>,
    principal: String,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_secs()
}

impl Scoped {
    fn update(&self, cursor: &ThreadCursor) -> UpdateItemFluentBuilder {
        self.history
            .db
            .update_item()
            .table_name(&self.history.table)
            .key("principal_id", S(self.principal.clone()))
            .key("thread_id", S(cursor.thread_id()))
            .expression_attribute_values(":next", S(cursor.id().into()))
    }

    fn key(&self, id: &str) -> String {
        format!("threads/{}/{id}.zst", self.principal)
    }

    async fn acquire(&self, cursor: &ThreadCursor, previous: &str) -> Result<(), ThreadError> {
        let time = now();
        // Check expiry here, not via asynchronous DynamoDB TTL deletion. An SDK
        // retry with the same claim ID is safe even if the first response was lost.
        let update = self.update(cursor)
            .condition_expression("head_id = :prev AND expires_at > :now AND (attribute_not_exists(claim_id) OR claim_id = :next)")
            .update_expression("SET claim_id = :next")
            .expression_attribute_values(":prev", S(previous.into()))
            .expression_attribute_values(":now", N(time.to_string()))
            .return_values_on_condition_check_failure(ReturnValuesOnConditionCheckFailure::AllOld);
        let error = match timeout(TIMEOUT, update.send()).await {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(error)) => Some(error),
            Err(_) => None,
        };
        let Some(UpdateItemError::ConditionalCheckFailedException(failure)) =
            error.as_ref().and_then(|e| e.as_service_error())
        else {
            // A transport failure can leave the outcome unknown.
            self.release(cursor).await;
            return Err(ThreadError::Missing);
        };
        let item = failure.item().ok_or(ThreadError::Missing)?;
        if let Some(N(expires)) = item.get("expires_at")
            && expires.parse::<u64>().is_ok_and(|expires| expires > time)
        {
            let matches = |key| matches!(item.get(key), Some(S(value)) if value == previous);
            if matches("parent_id") {
                return Err(ThreadError::Advanced);
            }
            if matches("head_id") && item.contains_key("claim_id") {
                return Err(ThreadError::Busy);
            }
        }
        Err(ThreadError::Missing)
    }

    async fn load(&self, previous: &str) -> Result<Vec<u8>, ThreadError> {
        let response = self
            .history
            .s3
            .get_object()
            .bucket(&self.history.bucket)
            .key(self.key(previous))
            .send()
            .await
            .map_err(|_| ThreadError::Missing)?;
        let size = response
            .content_length()
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&n| n <= ThreadCursor::MAX_BYTES)
            .ok_or(ThreadError::Missing)?;
        let mut data = Vec::with_capacity(size);
        let mut body = response.body;
        while let Some(chunk) = body.try_next().await.map_err(|_| ThreadError::Missing)? {
            if data.len() + chunk.len() > size {
                return Err(ThreadError::Missing);
            }
            data.extend_from_slice(&chunk);
        }
        if data.len() != size {
            return Err(ThreadError::Missing);
        }
        Ok(data)
    }

    async fn save(&self, cursor: &ThreadCursor, data: Vec<u8>) -> Result<()> {
        // Never publish a pointer before its upload succeeds. The bucket lifecycle
        // expires abandoned uploads and old turns without granting DeleteObject.
        self.history
            .s3
            .put_object()
            .bucket(&self.history.bucket)
            .key(self.key(cursor.id()))
            .if_none_match("*")
            .body(data.into())
            .send()
            .await?;
        let time = now();
        let update = self.update(cursor).expression_attribute_values(
            ":expiry",
            N((time + ThreadCursor::TTL_SECONDS).to_string()),
        );
        let update = match cursor.previous() {
            None => update
                .condition_expression("attribute_not_exists(principal_id)")
                .update_expression("SET head_id = :next, expires_at = :expiry"),
            Some(previous) => update
                .condition_expression("head_id = :prev AND claim_id = :next AND expires_at > :now")
                .expression_attribute_values(":prev", S(previous.into()))
                .expression_attribute_values(":now", N(time.to_string()))
                .update_expression(
                    "SET parent_id = :prev, head_id = :next, expires_at = :expiry REMOVE claim_id",
                ),
        };
        update.send().await?;
        Ok(())
    }
}

impl ThreadStore for Scoped {
    fn claim<'a>(
        &'a self,
        cursor: &'a ThreadCursor,
    ) -> BoxFuture<'a, Result<Vec<u8>, ThreadError>> {
        Box::pin(async move {
            let previous = cursor.previous().ok_or(ThreadError::Missing)?;
            self.acquire(cursor, previous).await?;
            let result = timeout(TIMEOUT, self.load(previous))
                .await
                .unwrap_or(Err(ThreadError::Missing));
            if result.is_err() {
                self.release(cursor).await;
            }
            result
        })
    }

    fn commit<'a>(
        &'a self,
        cursor: &'a ThreadCursor,
        data: Option<Vec<u8>>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            // A failed commit leaves the old claim spent until TTL, never
            // available for a second inference with the same previous message.
            let Some(data) = data else {
                return false;
            };
            matches!(timeout(TIMEOUT, self.save(cursor, data)).await, Ok(Ok(())))
        })
    }

    fn release<'a>(&'a self, cursor: &'a ThreadCursor) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let release = self
                .update(cursor)
                .condition_expression("claim_id = :next")
                .update_expression("REMOVE claim_id");
            let _ = timeout(TIMEOUT, release.send()).await;
        })
    }
}
