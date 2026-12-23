use axum::{http::StatusCode, response::IntoResponse};
use serde_json::{Value, json};

use super::*;
use crate::aws_test::{Aws, ok, rejected};

impl Aws {
    fn history(&self) -> Arc<History> {
        let config = &self.config;
        Arc::new(History {
            s3: aws_sdk_s3::Client::from_conf(
                aws_sdk_s3::config::Builder::from(config)
                    .force_path_style(true)
                    .build(),
            ),
            db: aws_sdk_dynamodb::Client::new(config),
            table: "test-history".into(),
            bucket: "test-bucket".into(),
        })
    }

    fn update(&mut self, cursor: &ThreadCursor, principal: &str) -> Result<Value> {
        let request = self.request("DynamoDB_20120810.UpdateItem")?;
        assert_eq!(request["TableName"], "test-history");
        assert_eq!(
            request["Key"],
            json!({"principal_id":{"S":principal},"thread_id":{"S":cursor.thread_id()}})
        );
        assert_eq!(
            request["ExpressionAttributeValues"][":next"]["S"],
            cursor.id()
        );
        Ok(request)
    }
}

#[tokio::test]
async fn gateway_scopes_continuations_by_trusted_context_only() -> Result<()> {
    use crate::gateway::{
        handle,
        tests::{AWS_ISSUER, issuers, rest_event},
    };

    let mut aws = Aws::start((0..4).map(|_| rejected(json!({}))).collect()).await?;
    let proxy = aiws_siwc::InferenceProxy::for_gateway(Some("synthetic")).await?;
    let first = ThreadCursor::create();
    let mut scopes = Vec::new();
    for (scheme, id, claims, expected) in [
        ("api-key", Some("one"), json!(null), StatusCode::NOT_FOUND),
        ("api-key", Some("two"), json!(null), StatusCode::NOT_FOUND),
        (
            "jwt",
            None,
            json!({"iss":AWS_ISSUER,"sub":"role", "jti":"one"}),
            StatusCode::NOT_FOUND,
        ),
        (
            "jwt",
            None,
            json!({"iss":AWS_ISSUER,"sub":"role", "jti":"two"}),
            StatusCode::NOT_FOUND,
        ),
        (
            "jwt",
            None,
            json!({"iss":AWS_ISSUER,"sub":"role"}),
            StatusCode::BAD_REQUEST,
        ),
        ("api-key", None, json!(null), StatusCode::UNAUTHORIZED),
    ] {
        let event = rest_event(
            &format!("/siwc/{scheme}/v1/messages"),
            None,
            id,
            json!({"claims":claims}),
        )?;
        let mut request: lambda_http::Request = event.into();
        request
            .headers_mut()
            .insert("anthropic-beta", "message-threads-2026-08-12".parse()?);
        request
            .headers_mut()
            .insert("x-api-key-id", "spoofed".parse()?);
        *request.body_mut() = lambda_http::Body::Text(
            json!({
                "thread":{"type":"continue","previous_message_id":format!("msg_{}",first.id())}
            })
            .to_string(),
        );
        let reply = handle(proxy.router(), request, Some(aws.history()), &issuers()).await?;
        assert_eq!(reply.status(), expected);
        if expected == StatusCode::NOT_FOUND {
            let (_, body) = aws.calls.try_recv()?;
            let update: Value = serde_json::from_slice(&body)?;
            assert_eq!(update["Key"]["thread_id"]["S"], first.thread_id());
            let scope = update["Key"]["principal_id"]["S"]
                .as_str()
                .expect("principal")
                .to_owned();
            assert_eq!(scope.len(), 64);
            assert!(!scopes.contains(&scope));
            scopes.push(scope);
        }
        assert!(aws.calls.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn refreshed_oidc_token_claims_the_same_thread_without_replay() -> Result<()> {
    use crate::gateway::{
        handle,
        tests::{OIDC_ISSUER, issuers, rest_event},
    };
    use axum::{Extension, Router, routing::post};

    let mut aws = Aws::start(vec![ok(), ok(), ok(), "snapshot".into_response()]).await?;
    let first = ThreadCursor::create();
    let next = ThreadCursor::continuation(first.id()).expect("valid cursor");
    for (token, cursor) in [("first", first.clone()), ("refreshed", next.clone())] {
        let event = rest_event(
            "/siwc/jwt/v1/messages",
            None,
            None,
            json!({"claims":{
                "iss":OIDC_ISSUER,"sub":"alice","jti":token
            }}),
        )?;
        let router = Router::new().route(
            "/v1/messages",
            post(
                move |Extension(store): Extension<Arc<dyn ThreadStore>>| async move {
                    if cursor.previous().is_none() {
                        assert!(store.commit(&cursor, Some(b"snapshot".to_vec())).await);
                    } else {
                        assert_eq!(store.claim(&cursor).await, Ok(b"snapshot".to_vec()));
                    }
                },
            ),
        );
        let reply = handle(router, event.into(), Some(aws.history()), &issuers()).await?;
        assert_eq!(reply.status(), StatusCode::OK);
    }
    let (put, _) = aws.calls.try_recv()?;
    let created = aws.request("DynamoDB_20120810.UpdateItem")?;
    let scope = created["Key"]["principal_id"]["S"].as_str().expect("scope");
    assert_eq!(created["Key"]["thread_id"]["S"], first.thread_id());
    aws.update(&next, scope)?;
    let (get, _) = aws.calls.try_recv()?;
    assert_eq!(get.uri.path(), put.uri.path());
    Ok(())
}

#[tokio::test]
async fn uploads_before_publishing_and_claims_before_loading() -> Result<()> {
    let mut aws = Aws::start(vec![
        StatusCode::OK.into_response(),
        ok(),
        ok(),
        "snapshot".into_response(),
        StatusCode::OK.into_response(),
        ok(),
    ])
    .await?;
    let store = aws.history().scoped("alice".into());
    let first = ThreadCursor::create();
    let before = now();
    assert!(store.commit(&first, Some(b"snapshot".to_vec())).await);
    let (put, _) = aws.calls.try_recv()?;
    assert_eq!(put.method, "PUT");
    assert_eq!(
        put.uri.path(),
        format!("/test-bucket/threads/alice/{}.zst", first.id())
    );
    assert_eq!(put.headers["if-none-match"], "*");
    let create = aws.update(&first, "alice")?;
    assert_eq!(
        create["ConditionExpression"],
        "attribute_not_exists(principal_id)"
    );
    let expires = create["ExpressionAttributeValues"][":expiry"]["N"]
        .as_str()
        .expect("expiry")
        .parse::<u64>()?;
    assert!((before + 3600..=now() + 3600).contains(&expires));
    let next = ThreadCursor::continuation(first.id()).expect("valid cursor");
    assert_eq!(store.claim(&next).await, Ok(b"snapshot".to_vec()));
    let claim = aws.update(&next, "alice")?;
    assert_eq!(claim["ExpressionAttributeValues"][":prev"]["S"], first.id());
    assert_eq!(
        claim["ConditionExpression"],
        "head_id = :prev AND expires_at > :now AND (attribute_not_exists(claim_id) OR claim_id = :next)"
    );
    let (get, _) = aws.calls.try_recv()?;
    assert_eq!(get.method, "GET");
    assert_eq!(get.uri.path(), put.uri.path());
    assert!(store.commit(&next, Some(b"updated".to_vec())).await);
    let (put2, _) = aws.calls.try_recv()?;
    assert_ne!(put2.uri.path(), put.uri.path());
    let update = aws.update(&next, "alice")?;
    assert_eq!(
        update["ConditionExpression"],
        "head_id = :prev AND claim_id = :next AND expires_at > :now"
    );
    assert_eq!(
        update["UpdateExpression"],
        "SET parent_id = :prev, head_id = :next, expires_at = :expiry REMOVE claim_id"
    );
    assert!(aws.calls.is_empty());
    Ok(())
}

#[tokio::test]
async fn rejects_contended_spent_expired_and_foreign_cursors_before_s3() -> Result<()> {
    let first = ThreadCursor::create();
    let next = ThreadCursor::continuation(first.id()).expect("valid cursor");
    let expires = (now() + 3600).to_string();
    for (principal, item, error) in [
        (
            "alice",
            json!({"expires_at":{"N":expires},"head_id":{"S":first.id()},"claim_id":{"S":"other"}}),
            ThreadError::Busy,
        ),
        (
            "alice",
            json!({"expires_at":{"N":expires},"parent_id":{"S":first.id()}}),
            ThreadError::Advanced,
        ),
        (
            "alice",
            json!({"expires_at":{"N":"1"},"parent_id":{"S":first.id()}}),
            ThreadError::Missing,
        ),
        ("bob", json!({}), ThreadError::Missing),
    ] {
        let mut aws = Aws::start(vec![rejected(item)]).await?;
        let store = aws.history().scoped(principal.into());
        assert_eq!(store.claim(&next).await, Err(error));
        aws.update(&next, principal)?;
        assert!(aws.calls.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn absent_snapshot_neither_publishes_nor_releases_the_claim() -> Result<()> {
    let mut aws = Aws::start(vec![ok(), "snapshot".into_response()]).await?;
    let store = aws.history().scoped("alice".into());
    let first = ThreadCursor::create();
    let next = ThreadCursor::continuation(first.id()).expect("valid cursor");
    assert_eq!(store.claim(&next).await, Ok(b"snapshot".to_vec()));
    aws.update(&next, "alice")?;
    assert_eq!(aws.calls.try_recv()?.0.method, "GET");

    assert!(!store.commit(&next, None).await);
    assert!(aws.calls.is_empty());
    Ok(())
}

#[tokio::test]
async fn failed_upload_cannot_publish_and_failed_read_releases_only_its_owner() -> Result<()> {
    let mut aws = Aws::start(vec![
        StatusCode::FORBIDDEN.into_response(),
        ok(),
        StatusCode::NOT_FOUND.into_response(),
        ok(),
    ])
    .await?;
    let store = aws.history().scoped("alice".into());
    let first = ThreadCursor::create();
    assert!(!store.commit(&first, Some(b"test".to_vec())).await);
    assert_eq!(aws.calls.try_recv()?.0.method, "PUT");
    assert!(aws.calls.is_empty());
    let next = ThreadCursor::continuation(first.id()).expect("valid cursor");
    assert_eq!(store.claim(&next).await, Err(ThreadError::Missing));
    aws.update(&next, "alice")?;
    assert_eq!(aws.calls.try_recv()?.0.method, "GET");
    let release = aws.update(&next, "alice")?;
    assert_eq!(release["ConditionExpression"], "claim_id = :next");
    assert_eq!(release["UpdateExpression"], "REMOVE claim_id");
    assert!(aws.calls.is_empty());
    Ok(())
}
