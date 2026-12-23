use axum::{Json, http::StatusCode, response::IntoResponse};
use serde_json::{Value, json};

use super::*;
use crate::aws_test::{Aws, ok, rejected};

const TABLE: &str = "test-oauth";

impl Aws {
    fn credentials(&self) -> Credentials {
        Credentials {
            table: Some((Client::new(&self.config), TABLE.into())),
            legacy: Some((
                aws_sdk_ssm::Client::new(&self.config),
                "test-access-token".into(),
            )),
        }
    }

    fn oauth_update(&mut self, owner: Uuid) -> Result<Value> {
        let request = self.request("DynamoDB_20120810.UpdateItem")?;
        assert_eq!(request["TableName"], TABLE);
        assert_eq!(request["Key"], json!({"id":{"S":"active"}}));
        assert_eq!(
            request["ExpressionAttributeValues"][":owner"]["S"],
            owner.to_string()
        );
        Ok(request)
    }
}

#[tokio::test]
async fn only_an_absent_grant_may_load_the_legacy_parameter() -> Result<()> {
    let mut aws = Aws::start(vec![
        ok(),
        Json(json!({"Parameters":[{"Name":"test-access-token","Value":"manual","Type":"SecureString"}]})).into_response(),
        Json(json!({"Item":{"revoked":{"BOOL":true}}})).into_response(),
        Json(json!({"Item":{"claim_id":{"S":"busy"}}})).into_response(),
        Json(json!({"Item":{"id":{"S":"active"}}})).into_response(),
        StatusCode::FORBIDDEN.into_response(),
    ]).await?;
    let store = aws.credentials();
    assert!(matches!(store.load().await?, Grant::Manual(value) if value == "manual"));
    let read = aws.request("DynamoDB_20120810.GetItem")?;
    assert_eq!(read["ConsistentRead"], true);
    assert_eq!(read["TableName"], TABLE);
    assert_eq!(read["Key"], json!({"id":{"S":"active"}}));
    assert!(
        !read["ProjectionExpression"]
            .as_str()
            .expect("projection")
            .contains("refresh_token")
    );
    let legacy = aws.request("AmazonSSM.GetParameters")?;
    assert_eq!(legacy["WithDecryption"], true);
    assert!(matches!(store.load().await?, Grant::Revoked));
    assert!(matches!(store.load().await?, Grant::Busy));
    assert!(store.load().await.is_err());
    assert!(store.load().await.is_err());
    for _ in 0..4 {
        aws.request("DynamoDB_20120810.GetItem")?;
    }
    assert!(aws.calls.is_empty());
    Ok(())
}

#[tokio::test]
async fn blue_requires_an_unclaimed_grant_without_blocking_green_cold_starts() -> Result<()> {
    use crate::gateway::{invoke, tests::rest_event};
    use lambda_http::{LambdaEvent, StreamAdapter, service_fn, tower::ServiceExt};
    use std::sync::Arc;

    let busy = || Json(json!({"Item":{"claim_id":{"S":"pending"}}})).into_response();
    let mut aws = Aws::start(vec![
        busy(),
        Json(json!({"Item":{"client_id":{"S":"client"},"revision":{"S":"recovered"},"refresh_token":{"S":"replacement"}}}))
            .into_response(),
        StatusCode::FORBIDDEN.into_response(),
    ])
    .await?;
    let proxy = Arc::new(aiws_siwc::InferenceProxy::for_gateway_store(
        aws.credentials(),
    )?);
    for (alias, status) in [
        ("green", StatusCode::UNAUTHORIZED),
        ("blue", StatusCode::SERVICE_UNAVAILABLE),
        ("blue", StatusCode::UNAUTHORIZED),
        ("blue", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let service = service_fn(|request| invoke(proxy.clone(), request, None, Arc::default()));
        let request = rest_event("/siwc/api-key/v1/responses", None, None, json!(null))?;
        let mut event = LambdaEvent::new(request, Default::default());
        event.context.invoked_function_arn =
            format!("arn:aws:lambda:us-east-1:123456789012:function:test:{alias}");
        let response = StreamAdapter::from(service).oneshot(event).await?;
        assert_eq!(response.metadata_prelude.status_code, status);
    }
    for _ in 0..3 {
        aws.request("DynamoDB_20120810.GetItem")?;
    }
    assert!(aws.calls.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_missing_or_malformed_refresh_token_fails_the_release_probe() -> Result<()> {
    let item = json!({"client_id":{"S":"client"},"revision":{"S":"revision"}});
    let mut aws = Aws::start(
        [
            None,
            Some(json!({"S":""})),
            Some(json!({"S":"bad token"})),
            Some(json!({"N":"1"})),
        ]
        .into_iter()
        .map(|token| {
            let mut row = item.clone();
            if let Some(token) = token {
                row["refresh_token"] = token;
            }
            Json(json!({"Item":row})).into_response()
        })
        .collect(),
    )
    .await?;
    let proxy = aiws_siwc::InferenceProxy::for_gateway_store(aws.credentials())?;
    for _ in 0..4 {
        assert!(!proxy.credentials_ready().await);
        let read = aws.request("DynamoDB_20120810.GetItem")?;
        assert!(
            read["ProjectionExpression"]
                .as_str()
                .expect("projection")
                .contains("refresh_token")
        );
    }
    assert!(aws.calls.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_unusable_claim_is_retired_not_retried_as_contention() -> Result<()> {
    let attempt = Attempt::new("client".into(), "revision".into())?;
    let mut aws = Aws::start(vec![
        Json(json!({"Attributes":{"claim_id":{"S":attempt.owner.to_string()}}})).into_response(),
        ok(),
    ])
    .await?;
    let store = aws.credentials();
    assert!(matches!(store.claim(&attempt).await?, Claim::NoToken));
    let claim = aws.oauth_update(attempt.owner)?;
    assert!(
        !claim["ConditionExpression"]
            .as_str()
            .expect("condition")
            .contains("attribute_exists(refresh_token)")
    );
    let retire = aws.oauth_update(attempt.owner)?;
    assert_eq!(retire["ConditionExpression"], "claim_id = :owner");
    assert!(
        retire["UpdateExpression"]
            .as_str()
            .expect("expression")
            .contains("revoked = :yes")
    );
    Ok(())
}

#[tokio::test]
async fn claims_pin_the_observed_registration_and_revision() -> Result<()> {
    let mut aws = Aws::start(vec![
        Json(json!({"Item":{"client_id":{"S":"client_1"},"revision":{"S":"before"},"access_token":{"S":"old"},"refresh_at":{"N":"11"},"expires_at":{"N":"12"}}})).into_response(),
        rejected(json!({})),
    ]).await?;
    let store = aws.credentials();
    let Grant::Active(attempt, Some(access)) = store.load().await? else {
        bail!("expected a grant")
    };
    assert_eq!((access.refresh_at, access.expires_at), (11, 12));
    assert!(matches!(store.claim(&attempt).await?, Claim::Changed));
    aws.request("DynamoDB_20120810.GetItem")?;
    let request = aws.oauth_update(attempt.owner)?;
    assert_eq!(
        request["ExpressionAttributeValues"][":version"]["S"],
        "before"
    );
    assert_eq!(
        request["ExpressionAttributeValues"][":client"]["S"],
        "client_1"
    );
    assert_eq!(
        request["ConditionExpression"],
        "revision = :version AND client_id = :client AND attribute_not_exists(revoked) AND (attribute_not_exists(claim_id) OR claim_id = :owner)"
    );
    assert!(aws.calls.is_empty());
    Ok(())
}

#[tokio::test]
async fn rotation_publishes_both_tokens_only_for_the_owner_and_acknowledges_lost_replies()
-> Result<()> {
    let attempt = Attempt::new("client".into(), "old".into())?;
    let owner = attempt.owner;
    let mut aws = Aws::start(vec![
        Json(json!({"Attributes":{"claim_id":{"S":owner.to_string()},"refresh_token":{"S":"previous"}}})).into_response(),
        ok(),
        rejected(json!({"revision":{"S":owner.to_string()}})),
        rejected(json!({"revision":{"S":"new-login"}})),
    ]).await?;
    let store = aws.credentials();
    assert!(matches!(store.claim(&attempt).await?, Claim::Acquired(token) if token == "previous"));
    let rotation = Update::Rotate(
        "next".into(),
        Some(Access {
            token: "new".into(),
            refresh_at: 40,
            expires_at: 45,
        }),
    );
    assert!(store.finish(owner, &rotation).await?);
    assert!(store.finish(owner, &rotation).await?);
    assert!(!store.finish(owner, &rotation).await?);
    let claim = aws.oauth_update(owner)?;
    assert_eq!(claim["UpdateExpression"], "SET claim_id = :owner");
    for _ in 0..3 {
        let write = aws.oauth_update(owner)?;
        assert_eq!(write["ConditionExpression"], "claim_id = :owner");
        assert_eq!(write["ReturnValuesOnConditionCheckFailure"], "ALL_OLD");
        assert_eq!(write["ExpressionAttributeValues"][":next"]["S"], "next");
        assert_eq!(write["ExpressionAttributeValues"][":access"]["S"], "new");
        assert_eq!(write["ExpressionAttributeValues"][":expiry"]["N"], "45");
    }
    Ok(())
}

#[tokio::test]
async fn transient_and_terminal_outcomes_do_not_restore_consumed_tokens() -> Result<()> {
    let owner = Uuid::new_v4();
    let mut aws = Aws::start(vec![ok(), ok(), ok(), ok(), ok()]).await?;
    let store = aws.credentials();
    for update in [
        Update::Keep,
        Update::RequireLogin(None),
        Update::RequireLogin(Some("replacement".into())),
        Update::Revoke,
        Update::Rotate("replacement".into(), None),
    ] {
        assert!(store.finish(owner, &update).await?);
        let request = aws.oauth_update(owner)?;
        assert_eq!(request["ConditionExpression"], "claim_id = :owner");
        let expression = request["UpdateExpression"].as_str().expect("expression");
        match update {
            Update::Keep => assert_eq!(expression, "SET revision = :owner REMOVE claim_id"),
            Update::RequireLogin(replacement) => {
                assert!(expression.contains("revoked = :yes"));
                assert!(
                    expression.contains("REMOVE claim_id, access_token, refresh_at, expires_at")
                );
                assert_eq!(
                    expression.contains("refresh_token = :next"),
                    replacement.is_some()
                );
                assert_eq!(
                    request["ExpressionAttributeValues"][":next"]["S"],
                    json!(replacement)
                );
            }
            Update::Revoke => assert!(
                expression.contains("revoked = :yes REMOVE claim_id, refresh_token, access_token")
            ),
            Update::Rotate(..) => {
                assert!(expression.contains("refresh_token = :next REMOVE claim_id, access_token"))
            }
        }
    }
    Ok(())
}
