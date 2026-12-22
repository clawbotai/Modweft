//! Records provider requests, responses, usage, and timing.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

use tokio::sync::{mpsc, Mutex};

use crate::{
    model::{NewLlmCall, Usage},
    store::{BufferedLlmChunk, Store},
    Result,
};

use super::{is_valid_response_event, FinishReason, ModelEvent};

pub(crate) fn recorded_headers(
    config: &crate::config::ProviderConfig,
    defaults: &[(&str, &str)],
) -> serde_json::Value {
    let mut output = serde_json::Map::new();
    for (name, value) in defaults {
        output.insert((*name).into(), (*value).into());
    }
    for (name, value) in &config.custom_headers {
        if crate::model::is_sensitive_header(name.as_str()) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            output.insert(name.as_str().into(), value.into());
        }
    }
    serde_json::Value::Object(output)
}

#[derive(Clone)]
pub struct CallRecorder {
    inner: Arc<Inner>,
}

pub(super) struct CancelOnDrop {
    recorder: CallRecorder,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.recorder.is_finished() {
            return;
        }
        let recorder = self.recorder.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                call_id = recorder.call_id(),
                "unfinished LLM call dropped outside Tokio runtime"
            );
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = recorder.cancelled().await {
                tracing::warn!(call_id = recorder.call_id(), %error, "failed to mark dropped LLM call cancelled");
            }
        });
    }
}

struct Inner {
    call_id: String,
    started: Instant,
    detailed: bool,
    sender: mpsc::Sender<Write>,
    worker: Mutex<Option<tokio::task::JoinHandle<Result<()>>>>,
    first_text: AtomicBool,
    first_valid: AtomicBool,
    finished: AtomicBool,
}

enum Write {
    Request(serde_json::Value, usize, Option<bytes::Bytes>),
    Headers(i64, u16),
    FirstValid(i64),
    FirstText(i64),
    Chunk(BufferedLlmChunk),
    Usage(Usage),
    Finish {
        status: &'static str,
        reason: Option<&'static str>,
        elapsed: i64,
        kind: Option<&'static str>,
        message: Option<String>,
    },
}

const MAX_BUFFERED_CHUNKS: usize = 32;
const MAX_BUFFERED_BYTES: usize = 256 * 1024;
const MAX_BUFFER_AGE: std::time::Duration = std::time::Duration::from_millis(50);

async fn record(store: Store, call: NewLlmCall, mut receiver: mpsc::Receiver<Write>) -> Result<()> {
    store.start_llm_call(&call).await?;
    let id = &call.call_id;
    let mut chunks = Vec::with_capacity(MAX_BUFFERED_CHUNKS);
    let mut bytes = 0;
    let mut seq = 0;
    let mut deadline = None;
    loop {
        let event = if let Some(at) = deadline {
            match tokio::time::timeout_at(at, receiver.recv()).await {
                Ok(event) => event,
                Err(_) => {
                    store.record_llm_chunks(id, &chunks, call.detailed).await?;
                    chunks.clear();
                    bytes = 0;
                    deadline = None;
                    continue;
                }
            }
        } else {
            receiver.recv().await
        };
        match event {
            Some(Write::Request(headers, len, body)) => {
                store
                    .record_llm_request(id, &headers, len, body.as_deref())
                    .await?
            }
            Some(Write::Headers(elapsed, status)) => {
                store
                    .record_llm_response_headers(id, elapsed, status)
                    .await?
            }
            Some(Write::FirstValid(elapsed)) => {
                store.record_llm_first_valid_response(id, elapsed).await?
            }
            Some(Write::FirstText(elapsed)) => store.record_llm_first_text(id, elapsed).await?,
            Some(Write::Usage(usage)) => store.record_llm_usage(id, usage).await?,
            Some(Write::Chunk(mut chunk)) => {
                chunk.seq = seq;
                seq += 1;
                bytes += chunk.byte_count;
                chunks.push(chunk);
                deadline.get_or_insert_with(|| tokio::time::Instant::now() + MAX_BUFFER_AGE);
                if chunks.len() >= MAX_BUFFERED_CHUNKS || bytes >= MAX_BUFFERED_BYTES {
                    store.record_llm_chunks(id, &chunks, call.detailed).await?;
                    chunks.clear();
                    bytes = 0;
                    deadline = None;
                }
            }
            Some(Write::Finish {
                status,
                reason,
                elapsed,
                kind,
                message,
            }) => {
                store.record_llm_chunks(id, &chunks, call.detailed).await?;
                return store
                    .finish_llm_call(id, status, reason, elapsed, kind, message.as_deref())
                    .await;
            }
            None => {
                store.record_llm_chunks(id, &chunks, call.detailed).await?;
                return store
                    .finish_llm_call(id, "cancelled", None, 0, None, None)
                    .await;
            }
        }
    }
}

impl CallRecorder {
    pub fn start(store: Store, mut call: NewLlmCall) -> Self {
        call.detailed = store.detailed_logging();
        let (sender, receiver) = mpsc::channel(256);
        Self {
            inner: Arc::new(Inner {
                started: Instant::now(),
                call_id: call.call_id.clone(),
                detailed: call.detailed,
                sender,
                worker: Mutex::new(Some(tokio::spawn(record(store, call, receiver)))),
                first_text: AtomicBool::new(false),
                first_valid: AtomicBool::new(false),
                finished: AtomicBool::new(false),
            }),
        }
    }

    async fn send(&self, event: Write) -> Result<()> {
        if self.inner.sender.send(event).await.is_err() {
            self.drain().await?;
        }
        Ok(())
    }

    async fn drain(&self) -> Result<()> {
        let mut worker = self.inner.worker.lock().await;
        if let Some(handle) = worker.as_mut() {
            let result = handle.await;
            *worker = None;
            result.map_err(|error| crate::Error::Store(error.to_string()))??;
        }
        Ok(())
    }

    pub fn detailed(&self) -> bool {
        self.inner.detailed
    }

    pub fn is_finished(&self) -> bool {
        self.inner.finished.load(Ordering::Acquire)
    }

    pub(super) fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop {
            recorder: self.clone(),
        }
    }

    pub async fn request(
        &self,
        headers: serde_json::Value,
        body: &serde_json::Value,
    ) -> Result<()> {
        self.request_bytes(headers, &serde_json::to_vec(body)?.into())
            .await
    }

    pub(crate) async fn request_bytes(
        &self,
        headers: serde_json::Value,
        body: &bytes::Bytes,
    ) -> Result<()> {
        self.send(Write::Request(
            headers,
            body.len(),
            self.detailed().then(|| body.clone()),
        ))
        .await
    }

    pub async fn response_headers(&self, status: u16) -> Result<()> {
        self.send(Write::Headers(elapsed_ms(self.inner.started), status))
            .await
    }

    pub async fn response_chunk(&self, data: &[u8]) -> Result<()> {
        if self.is_finished() {
            return Ok(());
        }
        let elapsed = elapsed_ms(self.inner.started);
        let chunk = if self.detailed() {
            BufferedLlmChunk::new(0, elapsed, data)
        } else {
            BufferedLlmChunk::metrics(0, elapsed, data.len())
        };
        self.send(Write::Chunk(chunk)).await
    }

    pub async fn event(&self, event: &ModelEvent) -> Result<()> {
        if !self.inner.first_valid.load(Ordering::Relaxed)
            && is_valid_response_event(event)
            && !self.inner.first_valid.swap(true, Ordering::Relaxed)
        {
            self.send(Write::FirstValid(elapsed_ms(self.inner.started)))
                .await?;
        }
        match event {
            ModelEvent::TextDelta(delta)
                if !self.inner.first_text.load(Ordering::Relaxed)
                    && !delta.trim().is_empty()
                    && !self.inner.first_text.swap(true, Ordering::Relaxed) =>
            {
                self.send(Write::FirstText(elapsed_ms(self.inner.started)))
                    .await?;
            }
            ModelEvent::Usage(usage) => self.usage(*usage).await?,
            ModelEvent::Done(reason) => self.completed(*reason).await?,
            _ => {}
        }
        Ok(())
    }

    pub async fn usage(&self, usage: Usage) -> Result<()> {
        self.send(Write::Usage(usage)).await
    }

    pub async fn completed(&self, reason: FinishReason) -> Result<()> {
        self.finish("completed", Some(finish_reason(reason)), None, None)
            .await
    }

    pub async fn failed(&self, error: &crate::Error) -> Result<()> {
        self.finish(
            "error",
            None,
            Some(error_kind(error)),
            Some(&error.to_string()),
        )
        .await
    }

    pub async fn cancelled(&self) -> Result<()> {
        self.finish("cancelled", None, None, None).await
    }

    async fn finish(
        &self,
        status: &'static str,
        reason: Option<&'static str>,
        kind: Option<&'static str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        if !self.is_finished() {
            let permit = self.inner.sender.reserve().await;
            if !self.inner.finished.swap(true, Ordering::AcqRel) {
                if let Ok(permit) = permit {
                    permit.send(Write::Finish {
                        status,
                        reason,
                        elapsed: elapsed_ms(self.inner.started),
                        kind,
                        message: error_message.map(str::to_owned),
                    });
                }
            }
        }
        self.drain().await
    }

    fn call_id(&self) -> &str {
        &self.inner.call_id
    }
}

fn elapsed_ms(started: Instant) -> i64 {
    started.elapsed().as_millis().min(i64::MAX as u128) as i64
}

fn finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolUse => "tool_use",
    }
}

fn error_kind(error: &crate::Error) -> &'static str {
    match error {
        crate::Error::Provider(_) | crate::Error::Http(_) => "provider",
        crate::Error::Cancelled => "cancelled",
        crate::Error::Database(_) | crate::Error::Store(_) => "store",
        _ => "internal",
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{
        ModelConfigInput, ModelType, NewLlmCall, ProviderType, OPENAI_CHAT_ENDPOINT,
    };

    use super::*;

    #[tokio::test]
    async fn dropping_an_unfinished_call_guard_marks_the_call_cancelled() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let model = store
            .create_model(&ModelConfigInput {
                sort_order: 0,
                display_name: "Test Model".into(),
                group_name: None,
                model_type: ModelType::OpenAi,
                base_url: "https://example.com/v1/chat/completions".into(),
                use_full_url: true,
                api_key: "test-key".into(),
                tooltip_data: "Test Model".into(),
                model_id: "test-model".into(),
                reasoning_effort: None,
                openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
                openai_extra_params_enabled: false,
                openai_extra_params: serde_json::json!({}),
                custom_headers_enabled: false,
                custom_headers: serde_json::json!({}),
                anthropic_extra_params_enabled: false,
                anthropic_extra_params: serde_json::json!({}),
                context_window_tokens: None,
                max_completion_tokens: None,
                anthropic_max_tokens: None,
                anthropic_thinking_effort: None,
                thinking_budget_tokens: None,
            })
            .await
            .unwrap();
        let recorder = CallRecorder::start(
            store.clone(),
            NewLlmCall {
                call_id: "cancel-on-drop".into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                model_hash: model.model_hash,
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://example.com".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://example.com/v1/chat/completions".into(),
                model_id: "test-model".into(),
                display_name: "Test Model".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            },
        );

        drop(recorder.cancel_on_drop());

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let status: Option<String> =
                sqlx::query_scalar("SELECT status FROM llm_calls WHERE call_id = ?")
                    .bind("cancel-on-drop")
                    .fetch_optional(store.pool())
                    .await
                    .unwrap();
            if status.as_deref() == Some("cancelled") {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "unfinished recorder stayed running after its stream was dropped"
            );
            tokio::task::yield_now().await;
        }
    }
}
