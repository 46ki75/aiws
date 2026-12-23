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

// API Gateway authorizes the exact issuer. This only selects the history key
// format for STS roles; proxy-api/siwc.tf reserves this hostname for them.
fn is_sts_issuer(issuer: &str) -> bool {
    issuer
        .strip_prefix("https://")
        .and_then(|host| host.strip_suffix(".tokens.sts.global.api.aws"))
        .is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

enum Caller<'a> {
    ApiKey(&'a str),
    Aws { subject: &'a str, claims: &'a Value },
    Oidc { issuer: &'a str, subject: &'a str },
}

impl<'a> Caller<'a> {
    fn jwt(claims: &'a Value) -> Option<Self> {
        let issuer = value(&claims["iss"])?;
        let subject = value(&claims["sub"])?;
        if is_sts_issuer(issuer) {
            Some(Self::Aws { subject, claims })
        } else {
            Some(Self::Oidc { issuer, subject })
        }
    }

    fn history_principal(self) -> Option<String> {
        match self {
            Self::ApiKey(id) => Some(principal(&["api-key", id])),
            Self::Aws { subject, claims } => aws_principal(subject, claims),
            Self::Oidc { issuer, subject } => Some(principal(&["oidc", issuer, subject])),
        }
    }
}

fn value(field: &Value) -> Option<&str> {
    field.as_str().filter(|s| !matches!(s.trim(), "" | "-"))
}

fn aws_principal(subject: &str, claims: &Value) -> Option<String> {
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
    let caller = match scheme {
        "api-key" => context
            .identity
            .api_key_id
            .as_deref()
            .filter(|id| !matches!(id.trim(), "" | "-"))
            .map(Caller::ApiKey),
        "jwt" => context
            .authorizer
            .fields
            .get("claims")
            .and_then(Caller::jwt),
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
    if let Some(caller) = caller {
        if path == "v1/messages"
            && let Some(history) = history
            && let Some(scope) = caller.history_principal()
        {
            request.extensions_mut().insert(history.scoped(scope));
        }
        request
            .extensions_mut()
            .insert(aiws_siwc::GatewayAuthorized);
    }
    *request.uri_mut() = uri;
    router.oneshot(request).await
}
