use std::{future::ready, time::Duration};

use anyhow::{Context, Result};
use axum::{body::Body, extract::Request as AxumRequest, routing::post};
use futures_util::{StreamExt, stream};
use lambda_http::{LambdaEvent, StreamAdapter, request::LambdaRequest, service_fn};
use serde_json::json;

use super::*;

fn event(path: &str, source_ip: Option<&str>) -> Result<LambdaRequest> {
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
            "identity": {"sourceIp": source_ip, "apiKey": "synthetic-gateway-key", "apiKeyId": "pi"}
        },
        "isBase64Encoded": true,
        "body": "e30="
    });
    Ok(serde_json::from_str(&event.to_string())?)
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
    let service = service_fn(move |request| handle(router.clone(), request));
    let invocation = LambdaEvent::new(
        event("/siwc/api-key/v1/responses", Some("2001:db8::1"))?,
        Default::default(),
    );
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
        Ok(())
    })
    .await?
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
        let request = event("/siwc/api-key/v1/messages", source)?.into();
        assert_eq!(
            handle(router.clone(), request).await?.status(),
            StatusCode::NO_CONTENT
        );
    }
    Ok(())
}

#[tokio::test]
async fn gateway_key_alone_reaches_input_validation_on_all_routes() -> Result<()> {
    let proxy = aiws_siwc::InferenceProxy::for_gateway(Some("upstream")).await?;
    for (route, status) in [
        ("responses", StatusCode::UNPROCESSABLE_ENTITY),
        ("messages", StatusCode::BAD_REQUEST),
        ("chat/completions", StatusCode::BAD_REQUEST),
    ] {
        let mut request: Request = event(&format!("/siwc/api-key/v1/{route}"), None)?.into();
        request.headers_mut().remove(header::AUTHORIZATION);
        // Deliberately malformed so no inference can run.
        *request.body_mut() = lambda_http::Body::Text("[]".into());
        let response = handle(proxy.router(), request).await?;
        assert_eq!(response.status(), status, "{route}");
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
        let mut request: Request = event(&format!("/siwc/api-key/v1/{route}"), None)?.into();
        let Some(RequestContext::ApiGatewayV1(context)) =
            request.extensions_mut().get_mut::<RequestContext>()
        else {
            anyhow::bail!("missing REST context")
        };
        context.identity.api_key_id = id.map(str::to_owned);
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
async fn rejects_other_authentication_paths_before_routing() -> Result<()> {
    let router = Router::new().fallback(|| async { StatusCode::OK });
    for path in [
        "/v1/responses",
        "/siwc/jwt/v1/responses",
        "/siwc/api-key-extra/v1/responses",
    ] {
        let response = handle(router.clone(), event(path, None)?.into()).await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    Ok(())
}
