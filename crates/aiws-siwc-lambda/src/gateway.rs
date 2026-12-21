use std::{convert::Infallible, net::IpAddr, sync::Arc};

use axum::{
    Router,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use lambda_http::{Request, RequestExt, request::RequestContext, tower::ServiceExt};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::history::History;

#[cfg(test)]
pub(crate) mod tests;

fn principal(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

fn jwt_principal(claims: &Value) -> Option<String> {
    fn value(field: &Value) -> Option<&str> {
        field.as_str().filter(|s| !matches!(s.trim(), "" | "-"))
    }
    let subject = value(&claims["sub"])?;
    let sts = &claims["https://sts.amazonaws.com/"];
    // STS sub is the shared IAM role, not the human. Only a trusted Identity
    // Center identity can continue across tokens; never use request tags.
    if let (Some(store), Some(user)) = (
        value(&sts["identity_store_arn"]),
        value(&sts["identity_store_user_id"]),
    ) {
        return Some(principal(&["jwt-user", subject, store, user]));
    }
    Some(principal(&["jwt-token", subject, value(&claims["jti"])?]))
}

pub(super) async fn invoke(
    proxy: Arc<aiws_siwc::InferenceProxy>,
    request: Request,
    history: Option<Arc<History>>,
) -> Result<Response, Infallible> {
    // Blue is reserved for release smoke tests. Use Lambda's invocation ARN,
    // never a client header. A busy grant is normal on green but not evidence
    // that the candidate can serve traffic after promotion.
    if request
        .lambda_context_ref()
        .is_some_and(|context| context.invoked_function_arn.ends_with(":blue"))
        && !proxy.credentials_ready().await
    {
        return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
    }
    handle(proxy.router(), request, history).await
}

pub(super) async fn handle(
    router: Router,
    mut request: Request,
    history: Option<Arc<History>>,
) -> Result<Response, Infallible> {
    // Neither raw client credentials nor the REST context belong in the proxy.
    request.headers_mut().remove("x-api-key");
    request.headers_mut().remove(header::AUTHORIZATION);
    let Some(RequestContext::ApiGatewayV1(context)) =
        request.extensions_mut().remove::<RequestContext>()
    else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    if let Some(ip) = context
        .identity
        .source_ip
        .as_deref()
        .and_then(|ip| ip.parse::<IpAddr>().ok())
    {
        request.extensions_mut().insert(ip);
    }

    // lambda_http adds the deployment stage to the URI, but not to the event path.
    let Some((scheme, path)) = request
        .raw_http_path()
        .strip_prefix("/siwc/")
        .and_then(|path| path.split_once('/'))
    else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    // REST API authorizer claims are under authorizer.claims, not HTTP API's jwt.claims.
    // API Gateway enforces the exact role ARN before forwarding a JWT request.
    let claims = context.authorizer.fields.get("claims");
    let identity = match scheme {
        "api-key" => context.identity.api_key_id.as_deref(),
        "jwt" => claims.and_then(|claims| claims["sub"].as_str()),
        _ => return Ok(StatusCode::NOT_FOUND.into_response()),
    };
    let mut uri = format!("/{path}");
    if let Some(query) = request.uri().query() {
        uri.push('?');
        uri.push_str(query);
    }
    let Ok(uri) = uri.parse() else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    if let Some(id) = identity.filter(|id| !matches!(id.trim(), "" | "-")) {
        let store = history
            .filter(|_| path == "v1/messages")
            .and_then(|history| {
                let scope = if scheme == "api-key" {
                    principal(&["api-key", id])
                } else {
                    jwt_principal(claims?)?
                };
                Some(history.scoped(scope))
            });
        if let Some(store) = store {
            request.extensions_mut().insert(store);
        }
        request
            .extensions_mut()
            .insert(aiws_siwc::GatewayAuthorized);
    }
    *request.uri_mut() = uri;
    router.oneshot(request).await
}
