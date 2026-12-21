//! Loopback-only AWS SDK fixture with synthetic credentials and ordered replies.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use aws_sdk_s3::config::{Credentials, Region, SharedCredentialsProvider};
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::Request,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{self, UnboundedReceiver};

pub(crate) struct Aws {
    pub config: aws_config::SdkConfig,
    pub calls: UnboundedReceiver<(Parts, Bytes)>,
}

impl Aws {
    pub async fn start(responses: Vec<Response>) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let config = aws_config::SdkConfig::builder()
            .behavior_version(aws_config::BehaviorVersion::latest())
            .region(Region::new("ap-northeast-1"))
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "test", "test", None, None, "test",
            )))
            .http_client(aws_smithy_http_client::Builder::new().build_http())
            .endpoint_url(format!("http://{}", listener.local_addr()?))
            .build();
        let (tx, calls) = mpsc::unbounded_channel();
        let responses = Arc::new(Mutex::new(VecDeque::from(responses)));
        let app = Router::new().fallback(move |request: Request| {
            let tx = tx.clone();
            let responses = responses.clone();
            async move {
                let (parts, body) = request.into_parts();
                let data = to_bytes(body, 65536).await.expect("small test request");
                tx.send((parts, data)).expect("captured request");
                responses
                    .lock()
                    .expect("responses")
                    .pop_front()
                    .unwrap_or_else(|| StatusCode::BAD_REQUEST.into_response())
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(Self { config, calls })
    }

    pub fn request(&mut self, operation: &str) -> Result<Value> {
        let (parts, body) = self.calls.try_recv()?;
        assert_eq!(parts.headers["x-amz-target"], operation);
        Ok(serde_json::from_slice(&body)?)
    }
}

pub fn ok() -> Response {
    Json(json!({})).into_response()
}

pub fn rejected(item: Value) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"__type":"ConditionalCheckFailedException", "Item":item})),
    )
        .into_response()
}
