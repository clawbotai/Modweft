//! Sends one Provider HTTP attempt without applying retry policy.

use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

use super::{map_sse_error, recorder::recorded_headers, CallRecorder};
use crate::{config::ProviderConfig, model::Role};
use eventsource_stream::{Event, Eventsource};
use futures_util::{stream::BoxStream, StreamExt};

pub(super) struct Sse {
    source: BoxStream<'static, Result<Event>>,
    cancellation: CancellationToken,
}

impl Sse {
    pub(super) async fn next(&mut self) -> Result<Option<Event>> {
        tokio::select! {
            _=self.cancellation.cancelled()=>Ok(None),
            event=self.source.next()=>event.transpose(),
        }
    }
}

pub(super) async fn open(
    label: &'static str,
    client: &reqwest::Client,
    config: &ProviderConfig,
    body: serde_json::Value,
    recorder: Option<CallRecorder>,
    cancellation: &CancellationToken,
) -> Result<Option<Sse>> {
    let bytes: bytes::Bytes = serde_json::to_vec(&body)?.into();
    drop(body);
    let mut headers = vec![("content-type", "application/json")];
    let request = client.post(&config.request_url);
    let request = if matches!(config.kind, crate::config::ProviderKind::Anthropic) {
        headers.push(("anthropic-version", "2023-06-01"));
        request
            .header("x-api-key", &config.api_key)
            .header("anthropic-version", "2023-06-01")
    } else {
        request.bearer_auth(&config.api_key)
    };
    if let Some(recorder) = &recorder {
        recorder
            .request_bytes(recorded_headers(config, &headers), &bytes)
            .await?;
    }
    let mut request = request.headers(config.custom_headers.clone());
    if !config
        .custom_headers
        .contains_key(reqwest::header::CONTENT_TYPE)
    {
        request = request.header("content-type", "application/json");
    }
    let Attempt::Response(response) = send_once(
        label,
        || request.body(reqwest::Body::from(bytes)),
        cancellation,
        recorder.as_ref(),
    )
    .await?
    else {
        return Ok(None);
    };
    let mut chunks = response.bytes_stream();
    let recorded = async_stream::stream! {
        while let Some(chunk)=chunks.next().await{
            let result:Result<_>=async{
                let chunk=chunk?;
                if let Some(recorder)=&recorder {recorder.response_chunk(&chunk).await?;}
                Ok(chunk)
            }.await;
            yield result;
        }
    };
    let recorded: crate::config::ByteStream = match &config.hooks.frames {
        Some(frames) => frames(recorded.boxed()),
        None => recorded.boxed(),
    };
    let source = recorded
        .eventsource()
        .map(move |event| event.map_err(|e| map_sse_error(label, e)))
        .boxed();
    Ok(Some(Sse {
        source,
        cancellation: cancellation.clone(),
    }))
}

pub(super) fn image_url(mime_type: &str, data: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut url = format!("data:{mime_type};base64,");
    STANDARD.encode_string(data, &mut url);
    url
}

pub(super) fn role_name(role: &Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

pub(super) fn required_u64(label: &str, value: &serde_json::Value, name: &str) -> Result<u64> {
    value
        .get(name)
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| Error::Provider(format!("{label} event is missing {name}")))
}

#[derive(Debug)]
pub(crate) enum Attempt {
    Response(reqwest::Response),
    Cancelled,
}

pub(crate) async fn send_once<F>(
    label: &str,
    build: F,
    cancellation: &CancellationToken,
    recorder: Option<&CallRecorder>,
) -> Result<Attempt>
where
    F: FnOnce() -> reqwest::RequestBuilder,
{
    let response = tokio::select! {
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        response = build().send() => response,
    }?;
    if let Some(recorder) = recorder {
        recorder
            .response_headers(response.status().as_u16())
            .await?;
    }
    if response.status().is_success() {
        return Ok(Attempt::Response(response));
    }
    let status = response.status();
    let bytes = tokio::select! {
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        bytes = response.bytes() => bytes,
    }?;
    Err(Error::Provider(format!(
        "{label} {status}: {}",
        String::from_utf8_lossy(&bytes)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn server(response: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await;
            socket.write_all(response).await.unwrap();
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn non_success_status_is_one_failed_attempt() {
        let url =
            server(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\ndown").await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::Provider(message) if message.contains("503") && message.contains("down"))
        );
    }

    #[tokio::test]
    async fn response_body_transport_failure_is_one_failed_attempt() {
        let url =
            server(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\n\r\nshort").await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Http(_)));
    }

    #[tokio::test]
    async fn request_transport_failure_is_one_failed_attempt() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let url = format!("http://{address}");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Http(_)));
    }
}
