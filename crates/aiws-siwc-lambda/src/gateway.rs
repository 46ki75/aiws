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
    let Some(path) = request
        .raw_http_path()
        .strip_prefix("/siwc/api-key")
        .filter(|path| path.starts_with('/'))
    else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let mut uri = path.to_owned();
    if let Some(query) = request.uri().query() {
        uri.push('?');
        uri.push_str(query);
    }
    let Ok(uri) = uri.parse() else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    *request.uri_mut() = uri;

    // Only trust the gateway's key ID on methods that require a usage-plan key.
    if let Some(id) = context.identity.api_key_id.as_deref().map(str::trim)
        && !matches!(id, "" | "-")
    {
        request
            .extensions_mut()
            .insert(aiws_siwc::GatewayAuthorized);
    }
    router.oneshot(request).await
}
