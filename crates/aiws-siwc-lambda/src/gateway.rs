use std::{convert::Infallible, net::IpAddr};

use axum::{
    Router,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use lambda_http::{Request, RequestExt, request::RequestContext, tower::ServiceExt};

#[cfg(test)]
mod tests;

pub(super) async fn handle(router: Router, mut request: Request) -> Result<Response, Infallible> {
    // Both the REST context and the header can contain the gateway's metering key.
    // Messages would otherwise authenticate that key instead of the Bearer token.
    request.headers_mut().remove("x-api-key");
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
    // Only the API-key route can use the single-user proxy's authentication policy.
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
    router.oneshot(request).await
}
