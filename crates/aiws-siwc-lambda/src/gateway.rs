use std::{convert::Infallible, net::IpAddr};

use axum::{
    Router,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use lambda_http::{Request, RequestExt, request::RequestContext, tower::ServiceExt};

#[cfg(test)]
mod tests;

pub(super) async fn handle(router: Router, mut request: Request) -> Result<Response, Infallible> {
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
    let identity = match scheme {
        "api-key" => context.identity.api_key_id.as_deref(),
        "jwt" => context
            .authorizer
            .fields
            .get("claims")
            .and_then(|claims| claims["sub"].as_str()),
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
    *request.uri_mut() = uri;

    if let Some(id) = identity.map(str::trim)
        && !matches!(id, "" | "-")
    {
        request
            .extensions_mut()
            .insert(aiws_siwc::GatewayAuthorized);
    }
    router.oneshot(request).await
}
