//! HTTP client adapter bridging `reqwest` to `mymcps-mcp` and `mymcps-mcp-auth`.

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use http::header::{HeaderValue, USER_AGENT};
use mymcps_mcp::client::{
    BoxError as McpBoxError, HttpBody, HttpRequest as McpHttpRequest,
    HttpResponse as McpHttpResponse, HttpSend,
};
use mymcps_mcp_auth::{
    HttpFetch, HttpFetchError, HttpRequest as AuthHttpRequest, HttpResponse as AuthHttpResponse,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct ReqwestHttp {
    client: reqwest::Client,
}

impl ReqwestHttp {
    pub fn new(timeout: Duration) -> Result<Self, reqwest::Error> {
        let user_agent = format!("mymcp/{}", env!("CARGO_PKG_VERSION"));
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            .user_agent(user_agent)
            .build()?;
        Ok(Self { client })
    }

    pub fn inner(&self) -> &reqwest::Client {
        &self.client
    }
}

#[async_trait]
impl HttpSend for ReqwestHttp {
    async fn send(&self, request: McpHttpRequest) -> Result<McpHttpResponse, McpBoxError> {
        let mut builder = self
            .client
            .request(request.method, request.url)
            .headers(request.headers);
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let response = builder.send().await?;
        let status = response.status();
        let headers = response.headers().clone();
        let stream = response
            .bytes_stream()
            .map_err(|error| Box::new(error) as McpBoxError);
        let body: HttpBody = Box::pin(stream);
        Ok(McpHttpResponse {
            status,
            headers,
            body,
        })
    }
}

impl HttpFetch for ReqwestHttp {
    async fn fetch(&self, request: AuthHttpRequest) -> Result<AuthHttpResponse, HttpFetchError> {
        let mut headers = request.headers;
        if !headers.contains_key(USER_AGENT)
            && let Ok(value) =
                HeaderValue::from_str(&format!("mymcp/{}", env!("CARGO_PKG_VERSION")))
        {
            headers.insert(USER_AGENT, value);
        }
        let mut builder = self
            .client
            .request(request.method, request.url)
            .headers(headers);
        if !request.body.is_empty() {
            builder = builder.body(request.body);
        }
        let response = builder.send().await.map_err(HttpFetchError::network)?;
        let status = response.status();
        let headers = response.headers().clone();
        let final_url = response.url().clone();
        let body: Bytes = response.bytes().await.map_err(HttpFetchError::other)?;
        Ok(AuthHttpResponse {
            status,
            headers,
            body,
            url: Some(final_url),
        })
    }
}
