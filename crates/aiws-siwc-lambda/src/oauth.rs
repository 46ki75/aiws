//! One active upstream registration per account. A new login replaces the whole
//! item; a late claim or rotation from the previous login cannot overwrite it.

use std::{collections::HashMap, time::Duration};

use aiws_siwc::oauth::{Access, Attempt, Claim, Grant, OAuthStore, Update, valid_refresh_token};
use anyhow::{Context, Result, bail, ensure};
use aws_sdk_dynamodb::{
    Client,
    operation::update_item::{UpdateItemError, builders::UpdateItemFluentBuilder},
    types::{
        AttributeValue::{self, Bool, N, S},
        ReturnValue, ReturnValuesOnConditionCheckFailure,
    },
};
use futures_util::future::BoxFuture;
use tokio::time::timeout;
use uuid::Uuid;

use crate::parameters::secret;

#[cfg(test)]
mod tests;

const TIMEOUT: Duration = Duration::from_secs(5);
const ACTIVE: &str = "active";
type Item = HashMap<String, AttributeValue>;

pub(super) struct Credentials {
    pub table: Option<(Client, String)>,
    pub legacy: Option<(aws_sdk_ssm::Client, String)>,
}

fn string<'a>(item: &'a Item, key: &str) -> Result<&'a str> {
    match item.get(key) {
        Some(S(value)) if !value.trim().is_empty() => Ok(value),
        _ => bail!("Incomplete OAuth grant"),
    }
}

fn refresh_token(item: &Item) -> Option<&str> {
    string(item, "refresh_token")
        .ok()
        .filter(|token| valid_refresh_token(token))
}

fn grant(item: &Item) -> Result<Grant> {
    if item.contains_key("revoked") {
        return Ok(Grant::Revoked);
    }
    if item.contains_key("claim_id") {
        return Ok(Grant::Busy);
    }
    let attempt = Attempt::new(
        string(item, "client_id")?.into(),
        string(item, "revision")?.into(),
    )?;
    let access = match (
        item.get("access_token"),
        item.get("refresh_at"),
        item.get("expires_at"),
    ) {
        (None, None, None) => None,
        (Some(S(token)), Some(N(refresh)), Some(N(expiry))) => Some(Access {
            token: token.clone(),
            refresh_at: refresh.parse()?,
            expires_at: expiry.parse()?,
        }),
        _ => bail!("Incomplete OAuth access metadata"),
    };
    Ok(Grant::Active(attempt, access))
}

impl Credentials {
    async fn read(&self, probe: bool) -> Result<Grant> {
        if let Some((db, table)) = &self.table {
            // Ordinary reads omit the rotating secret. Only the release probe
            // validates it without claiming; it never returns it to the caller.
            const FIELDS: &str =
                "id, revision, client_id, access_token, refresh_at, expires_at, claim_id, revoked";
            let projection = if probe {
                format!("{FIELDS}, refresh_token")
            } else {
                FIELDS.to_owned()
            };
            let result = db
                .get_item()
                .table_name(table)
                .key("id", S(ACTIVE.into()))
                .consistent_read(true)
                .projection_expression(projection)
                .send()
                .await?;
            if let Some(item) = result.item() {
                let grant = grant(item)?;
                if probe && matches!(grant, Grant::Active(..)) {
                    ensure!(refresh_token(item).is_some(), "Incomplete OAuth grant");
                }
                return Ok(grant);
            }
        }
        // Only a never-seeded table can use SSM. Access errors, malformed items,
        // revocations and unresolved claims must never resurrect an old login.
        let Some((ssm, name)) = &self.legacy else {
            return Ok(Grant::Revoked);
        };
        let result = ssm
            .get_parameters()
            .names(name)
            .with_decryption(true)
            .send()
            .await?;
        Ok(Grant::Manual(secret(result.parameters(), name)?.into()))
    }

    fn update(&self, owner: Uuid) -> Result<UpdateItemFluentBuilder> {
        let (db, table) = self.table.as_ref().context("Missing OAuth table")?;
        Ok(db
            .update_item()
            .table_name(table)
            .key("id", S(ACTIVE.into()))
            .expression_attribute_values(":owner", S(owner.to_string())))
    }

    async fn acquire(&self, attempt: &Attempt) -> Result<Claim> {
        // A retry after a lost response is safe only for this owner and revision.
        let result = self.update(attempt.owner)?
            .condition_expression("revision = :version AND client_id = :client AND attribute_not_exists(revoked) AND (attribute_not_exists(claim_id) OR claim_id = :owner)")
            .expression_attribute_values(":version", S(attempt.version.clone()))
            .expression_attribute_values(":client", S(attempt.client_id.clone()))
            .update_expression("SET claim_id = :owner")
            .return_values(ReturnValue::AllNew)
            .send().await;
        match result {
            Ok(output) => {
                let item = output.attributes().context("Missing claimed credentials")?;
                ensure!(
                    string(item, "claim_id")? == attempt.owner.to_string(),
                    "OAuth ownership changed"
                );
                if let Some(token) = refresh_token(item) {
                    return Ok(Claim::Acquired(token.into()));
                }
                // Only the confirmed owner can retire a corrupt grant. Checking
                // token presence in the condition would look like a lost race.
                if self.commit(attempt.owner, &Update::Revoke).await? {
                    Ok(Claim::NoToken)
                } else {
                    Ok(Claim::Changed)
                }
            }
            Err(e)
                if e.as_service_error()
                    .is_some_and(UpdateItemError::is_conditional_check_failed_exception) =>
            {
                Ok(Claim::Changed)
            }
            Err(_) => bail!("Could not acquire OAuth claim"),
        }
    }

    async fn commit(&self, owner: Uuid, update: &Update) -> Result<bool> {
        let request = self
            .update(owner)?
            .condition_expression("claim_id = :owner")
            .return_values_on_condition_check_failure(ReturnValuesOnConditionCheckFailure::AllOld);
        let request = match update {
            Update::Keep => request.update_expression("SET revision = :owner REMOVE claim_id"),
            Update::Revoke => request
                .update_expression("SET revision = :owner, revoked = :yes REMOVE claim_id, refresh_token, access_token, refresh_at, expires_at")
                .expression_attribute_values(":yes", Bool(true)),
            Update::RequireLogin(replacement) => {
                // Use the same tombstone fence as revocation. Only a new login
                // may replace the item, even if the issuer sent a new token.
                let request = request.expression_attribute_values(":yes", Bool(true));
                if let Some(token) = replacement {
                    request.update_expression("SET revision = :owner, revoked = :yes, refresh_token = :next REMOVE claim_id, access_token, refresh_at, expires_at")
                        .expression_attribute_values(":next", S(token.clone()))
                } else {
                    request.update_expression("SET revision = :owner, revoked = :yes REMOVE claim_id, access_token, refresh_at, expires_at")
                }
            }
            Update::Rotate(token, access) => {
                let request = request.expression_attribute_values(":next", S(token.clone()));
                if let Some(access) = access {
                    request.update_expression("SET revision = :owner, refresh_token = :next, access_token = :access, refresh_at = :refresh, expires_at = :expiry REMOVE claim_id")
                        .expression_attribute_values(":access", S(access.token.clone()))
                        .expression_attribute_values(":refresh", N(access.refresh_at.to_string()))
                        .expression_attribute_values(":expiry", N(access.expires_at.to_string()))
                } else {
                    request.update_expression("SET revision = :owner, refresh_token = :next REMOVE claim_id, access_token, refresh_at, expires_at")
                }
            }
        };
        match request.send().await {
            Ok(_) => Ok(true),
            Err(e) => match e.as_service_error() {
                // The first write may have succeeded even though its reply was lost.
                Some(UpdateItemError::ConditionalCheckFailedException(failure)) => {
                    Ok(failure.item().and_then(|item| item.get("revision"))
                        == Some(&S(owner.to_string())))
                }
                _ => bail!("Could not persist OAuth rotation"),
            },
        }
    }
}

impl OAuthStore for Credentials {
    fn load(&self) -> BoxFuture<'_, Result<Grant>> {
        Box::pin(async move { timeout(TIMEOUT, self.read(false)).await? })
    }

    fn probe(&self) -> BoxFuture<'_, Result<Grant>> {
        Box::pin(async move { timeout(TIMEOUT, self.read(true)).await? })
    }

    fn claim<'a>(&'a self, attempt: &'a Attempt) -> BoxFuture<'a, Result<Claim>> {
        Box::pin(async move { timeout(TIMEOUT, self.acquire(attempt)).await? })
    }

    fn finish<'a>(&'a self, owner: Uuid, update: &'a Update) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { timeout(TIMEOUT, self.commit(owner, update)).await? })
    }
}
