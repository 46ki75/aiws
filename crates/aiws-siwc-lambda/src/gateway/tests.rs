use std::{future::ready, time::Duration};

use anyhow::{Context, Result};
use axum::{body::Body, extract::Request as AxumRequest, routing::post};
use futures_util::{StreamExt, stream};
use lambda_http::{LambdaEvent, StreamAdapter, request::LambdaRequest, service_fn};
use serde_json::json;

use super::*;

async fn handle(router: Router, request: Request) -> Result<Response, Infallible> {
    super::handle(router, request, None, &issuers()).await
}

fn key_event(path: &str, source_ip: Option<&str>) -> Result<LambdaRequest> {
    rest_event(path, source_ip, Some("pi"), json!(null))
}

pub(crate) const AWS_ISSUER: &str = "https://dev.tokens.sts.global.api.aws";
pub(crate) const OIDC_ISSUER: &str = "https://id.example.org/tenant/";
const OTHER_ISSUER: &str = "https://id.example.org/other";

pub(crate) fn issuers() -> JwtIssuers {
    JwtIssuers::parse(&json!({"aws": AWS_ISSUER, "oidc": [OIDC_ISSUER, OTHER_ISSUER]}).to_string())
        .expect("valid issuer configuration")
}

fn jwt_event(path: &str, source_ip: Option<&str>) -> Result<LambdaRequest> {
    rest_event(
        path,
        source_ip,
        None,
        json!({"claims": {
            "iss": AWS_ISSUER,
            "sub": "arn:aws:iam::741297776677:role/aiws-dev-jwt",
            "aud": "https://dev-aiws.ikuma.cloud",
            "iat": 1700000000,
            "https://sts.amazonaws.com/": {"aws_account": "741297776677"}
        }}),
    )
}

pub(crate) fn rest_event(
    path: &str,
    source_ip: Option<&str>,
    key_id: Option<&str>,
    authorizer: serde_json::Value,
) -> Result<LambdaRequest> {
    let event = json!({
        "path": path,
        "httpMethod": "POST",
        "headers": {
            "authorization": "Bearer synthetic-key",
            "content-type": "application/json",
            "X-API-Key": "synthetic-gateway-key",
            "x-forwarded-for": "192.0.2.1"
        },
        "queryStringParameters": {"beta": "true"},
        "requestContext": {
            "stage": "dev", "httpMethod": "POST",
            "authorizer": authorizer,
            "identity": {
                "sourceIp": source_ip,
                "apiKey": key_id.map(|_| "synthetic-gateway-key"),
                "apiKeyId": key_id
            }
        },
        "isBase64Encoded": true,
        "body": "e30="
    });
    Ok(serde_json::from_str(&event.to_string())?)
}

#[test]
fn history_never_shares_a_scope_between_callers_of_the_same_jwt_role() {
    let config = issuers();
    let jwt_principal = |mut claims: Value| {
        claims["iss"] = json!(AWS_ISSUER);
        config.caller(&claims)?.history_principal()
    };
    let subject = "arn:aws:iam::741297776677:role/aiws-dev-jwt";
    let first = json!({"sub":subject,"jti":"first"});
    let other = json!({"sub":subject,"jti":"second"});
    assert_eq!(jwt_principal(json!({"sub":subject})), None);
    assert_eq!(jwt_principal(json!({"sub":subject,"jti":" "})), None);
    let first = jwt_principal(first);
    assert_eq!(first, Some(principal(&["jwt-token", subject, "first"])));
    assert_ne!(first, jwt_principal(other));
    assert_ne!(first, Some(principal(&["api-key", "first"])));
    let user = |id, token| {
        json!({
            "sub": subject, "jti": token,
            "https://sts.amazonaws.com/": {"identity_store_arn":"store", "identity_store_user_id":id}
        })
    };
    assert_eq!(
        jwt_principal(user("alice", "a")),
        Some(principal(&["jwt-user", subject, "store", "alice"]))
    );
    assert_eq!(
        jwt_principal(user("alice", "a")),
        jwt_principal(user("alice", "b"))
    );
    assert_ne!(
        jwt_principal(user("alice", "a")),
        jwt_principal(user("bob", "a"))
    );
}

#[test]
fn oidc_history_uses_only_the_verified_issuer_and_subject() {
    let config = issuers();
    let scope = |claims: Value| {
        config
            .caller(&claims)
            .expect("trusted issuer and subject")
            .history_principal()
            .expect("caller has a history identity")
    };
    let first = scope(json!({"iss":OIDC_ISSUER,"sub":"alice"}));
    assert_eq!(first, principal(&["oidc", OIDC_ISSUER, "alice"]));
    let mut refreshed = json!({
        "iss":OIDC_ISSUER,"sub":"alice","jti":"new","email":"renamed@example.org",
        "https://sts.amazonaws.com/":{"identity_store_arn":"store","identity_store_user_id":"alice"}
    });
    assert_eq!(first, scope(refreshed.clone()));
    refreshed["iss"] = json!(AWS_ISSUER);
    assert_ne!(first, scope(refreshed));
    assert_ne!(first, scope(json!({"iss":OTHER_ISSUER,"sub":"alice"})));
    assert_ne!(first, scope(json!({"iss":OIDC_ISSUER,"sub":"bob"})));
}

#[test]
fn only_legacy_stages_rely_on_gateway_pinning_the_sts_issuer() {
    let legacy = JwtIssuers::default();
    let claims = json!({"iss":AWS_ISSUER,"sub":"role","jti":"first"});
    let old = legacy
        .caller(&claims)
        .expect("legacy STS")
        .history_principal();
    let new = issuers()
        .caller(&claims)
        .expect("configured STS")
        .history_principal();
    assert_eq!(old, new);
    for issuer in [
        OIDC_ISSUER,
        "https://other.example.org/fake.tokens.sts.global.api.aws",
    ] {
        assert!(legacy.caller(&json!({"iss":issuer,"sub":"role"})).is_none());
    }
    let foreign = json!({"iss":"https://other.tokens.sts.global.api.aws","sub":"role"});
    assert!(issuers().caller(&foreign).is_none());
}

#[test]
fn issuer_configuration_cannot_reclassify_aws_or_trust_unknown_issuers() {
    for raw in [
        "{}",
        "not json",
        r#"{"aws":"https://a","oidc":["https://a"]}"#,
        r#"{"aws":"https://a","oidc":["http://b"]}"#,
    ] {
        assert!(JwtIssuers::parse(raw).is_err());
    }
    let config =
        JwtIssuers::parse(&json!({"aws":AWS_ISSUER,"oidc":[]}).to_string()).expect("AWS only");
    assert!(
        config
            .caller(&json!({"iss":OIDC_ISSUER,"sub":"alice"}))
            .is_none()
    );
}

#[tokio::test]
async fn streams_the_first_event_before_the_response_finishes() -> Result<()> {
    let router = Router::new().route(
        "/v1/responses",
        post(|request: AxumRequest| async move {
            assert_eq!(request.uri(), "/v1/responses?beta=true");
            assert!(!request.headers().contains_key("x-api-key"));
            assert!(request.request_context_ref().is_none());
            assert!(!request.headers().contains_key(header::AUTHORIZATION));
            assert_eq!(
                request.extensions().get::<IpAddr>().copied(),
                Some("2001:db8::1".parse().expect("test IPv6"))
            );
            let body = axum::body::to_bytes(request.into_body(), 2)
                .await
                .expect("decoded request");
            assert_eq!(body, "{}");
            let events = stream::once(ready(Ok::<_, Infallible>("data: first\n\n")))
                .chain(stream::pending());
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(events),
            )
        }),
    );
    let source = Some("2001:db8::1");
    for event in [
        key_event("/siwc/api-key/v1/responses", source)?,
        jwt_event("/siwc/jwt/v1/responses", source)?,
    ] {
        let service = service_fn(|request| handle(router.clone(), request));
        let invocation = LambdaEvent::new(event, Default::default());
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut response = StreamAdapter::from(service).oneshot(invocation).await?;
            assert_eq!(response.metadata_prelude.status_code, StatusCode::OK);
            assert_eq!(
                response.metadata_prelude.headers[header::CONTENT_TYPE],
                "text/event-stream"
            );
            let data = response
                .stream
                .next()
                .await
                .context("missing SSE event")??;
            assert_eq!(data, "data: first\n\n");
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn never_uses_forwarded_headers_as_the_client_address() -> Result<()> {
    let router = Router::new().route(
        "/v1/messages",
        post(|request: AxumRequest| async move {
            assert!(request.extensions().get::<IpAddr>().is_none());
            StatusCode::NO_CONTENT
        }),
    );
    for source in [None, Some("192.0.2.2, 192.0.2.3")] {
        let request = key_event("/siwc/api-key/v1/messages", source)?.into();
        assert_eq!(
            handle(router.clone(), request).await?.status(),
            StatusCode::NO_CONTENT
        );
    }
    Ok(())
}

#[tokio::test]
async fn each_gateway_credential_alone_reaches_input_validation_on_its_routes() -> Result<()> {
    let proxy = aiws_siwc::InferenceProxy::for_gateway(Some("upstream")).await?;
    for (route, status) in [
        ("responses", StatusCode::UNPROCESSABLE_ENTITY),
        ("messages", StatusCode::BAD_REQUEST),
        ("chat/completions", StatusCode::BAD_REQUEST),
    ] {
        let mut key: Request = key_event(&format!("/siwc/api-key/v1/{route}"), None)?.into();
        key.headers_mut().remove(header::AUTHORIZATION);
        let mut jwt: Request = jwt_event(&format!("/siwc/jwt/v1/{route}"), None)?.into();
        jwt.headers_mut().remove("x-api-key");
        let mut oidc: Request = rest_event(
            &format!("/siwc/jwt/v1/{route}"),
            None,
            None,
            json!({"claims":{"iss":OIDC_ISSUER,"sub":"alice"}}),
        )?
        .into();
        oidc.headers_mut().remove("x-api-key");
        for mut request in [key, jwt, oidc] {
            // Deliberately malformed so no inference can run.
            *request.body_mut() = lambda_http::Body::Text("[]".into());
            let response = handle(proxy.router(), request).await?;
            assert_eq!(response.status(), status, "{route}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn raw_headers_cannot_authorize_the_proxy_without_gateway_context() -> Result<()> {
    let proxy = aiws_siwc::InferenceProxy::for_gateway(Some("upstream")).await?;
    for path in ["/v1/responses", "/v1/messages", "/v1/chat/completions"] {
        let request = AxumRequest::post(path)
            .header(header::HOST, "localhost")
            .header(header::AUTHORIZATION, "Bearer synthetic-key")
            .header("x-api-key", "synthetic-key")
            .body(Body::empty())?;
        let response = proxy.router().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        let body = axum::body::to_bytes(response.into_body(), 4096).await?;
        let error: Value = serde_json::from_slice(&body)?;
        assert_eq!(error["error"]["type"], "authentication_error");
        if path == "/v1/messages" {
            assert_eq!(error["type"], "error");
        }
    }
    Ok(())
}

#[tokio::test]
async fn headers_cannot_replace_the_gateway_key_id() -> Result<()> {
    let proxy = aiws_siwc::InferenceProxy::for_gateway(Some("upstream")).await?;
    for (route, id) in [
        ("responses", None),
        ("messages", None),
        ("chat/completions", None),
        ("responses", Some("")),
        ("responses", Some(" ")),
        ("responses", Some("-")),
    ] {
        let mut request: Request =
            rest_event(&format!("/siwc/api-key/v1/{route}"), None, id, json!(null))?.into();
        request.headers_mut().insert("x-api-key-id", "pi".parse()?);
        *request.body_mut() = lambda_http::Body::Text("[]".into());
        let response = handle(proxy.router(), request).await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{route}");
        assert!(!response.headers().contains_key(header::WWW_AUTHENTICATE));
        let body = axum::body::to_bytes(response.into_body(), 4096).await?;
        let error: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(error["error"]["type"], "authentication_error");
    }
    Ok(())
}

#[tokio::test]
async fn credentials_cannot_cross_between_routes() -> Result<()> {
    let proxy = aiws_siwc::InferenceProxy::for_gateway(Some("upstream")).await?;
    for (scheme, key_id, authorizer) in [
        (
            "api-key",
            None,
            json!({"claims":{"iss":AWS_ISSUER,"sub":"arn:aws:iam::741297776677:role/aiws-dev-jwt"}}),
        ),
        ("jwt", Some("pi"), json!(null)),
        ("jwt", None, json!(null)),
        ("jwt", None, json!({"claims":{}})),
        (
            "jwt",
            None,
            json!({"jwt":{"claims":{"iss":OIDC_ISSUER,"sub":"alice"}}}),
        ),
        ("jwt", None, json!({"claims":{"sub":"role"}})),
        (
            "jwt",
            None,
            json!({"claims":{"iss":"https://id.example.org/tenant","sub":"alice"}}),
        ),
        (
            "jwt",
            None,
            json!({"claims":{"iss":"https://unknown.example.org","sub":"alice","jti":"one"}}),
        ),
        ("jwt", None, json!({"claims":{"iss":OIDC_ISSUER}})),
        ("jwt", None, json!({"claims":{"iss":OIDC_ISSUER,"sub":" "}})),
        ("jwt", None, json!({"claims":{"iss":OIDC_ISSUER,"sub":"-"}})),
        (
            "jwt",
            None,
            json!({"claims":{"iss":AWS_ISSUER,"sub":["role"]}}),
        ),
        ("jwt", None, json!({"sub":"untrusted"})),
    ] {
        let mut request: Request = rest_event(
            &format!("/siwc/{scheme}/v1/responses"),
            None,
            key_id,
            authorizer,
        )?
        .into();
        *request.body_mut() = lambda_http::Body::Text("[]".into());
        let response = handle(proxy.router(), request).await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{scheme}");
    }
    Ok(())
}

#[tokio::test]
async fn rejects_other_authentication_paths_before_routing() -> Result<()> {
    let router = Router::new().fallback(|| async { StatusCode::OK });
    for path in [
        "/v1/responses",
        "/siwc/jwt-extra/v1/responses",
        "/siwc/api-key-extra/v1/responses",
    ] {
        let response = handle(router.clone(), key_event(path, None)?.into()).await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    Ok(())
}
