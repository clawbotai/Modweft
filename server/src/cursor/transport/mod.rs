//! Provides the request-scoped input, subscription, and terminal interface.

use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        conversation::TransportCommand,
        protocol::{connect, proto::agent::v1 as pb},
        services::observability::CursorTraceRecorder,
    },
    Error, Result,
};

mod registry;
pub use registry::*;
use std::collections::BTreeMap;
use tokio::sync::Notify;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportParent {
    pub request_id: String,
    pub tool_call_id: String,
}

#[derive(Clone)]
pub struct TransportHandle {
    request_id: String,
    commands: mpsc::Sender<TransportCommand>,
    output: Arc<OutputHub>,
    conversation_id: Arc<OnceLock<String>>,
    parent: Arc<OnceLock<TransportParent>>,
    trace: CursorTraceRecorder,
    pub(crate) lifecycle: TransportLifecycle,
    disconnect: CancellationToken,
}

impl TransportHandle {
    pub(crate) fn new(
        request_id: String,
        commands: mpsc::Sender<TransportCommand>,
        output: Arc<OutputHub>,
        trace: CursorTraceRecorder,
    ) -> Self {
        Self {
            request_id,
            commands,
            output,
            conversation_id: Arc::new(OnceLock::new()),
            parent: Arc::new(OnceLock::new()),
            trace,
            lifecycle: TransportLifecycle::new(),
            disconnect: CancellationToken::new(),
        }
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn set_conversation_id(&self, conversation_id: &str) -> Result<()> {
        if conversation_id.is_empty() {
            return Err(Error::Protocol("Cursor conversation id is required".into()));
        }
        if self
            .conversation_id
            .get()
            .is_some_and(|current| current != conversation_id)
        {
            return Err(Error::Protocol(format!(
                "conflicting conversation ids for request {}",
                self.request_id
            )));
        }
        let _ = self.conversation_id.set(conversation_id.into());
        Ok(())
    }

    pub fn conversation_id(&self) -> Option<&str> {
        self.conversation_id.get().map(String::as_str)
    }

    pub fn set_parent(&self, parent: TransportParent) -> Result<()> {
        if parent.request_id.is_empty() || parent.tool_call_id.is_empty() {
            return Err(Error::Protocol("Cursor parent ids are required".into()));
        }
        if self.parent.get().is_some_and(|current| current != &parent) {
            return Err(Error::Protocol(format!(
                "conflicting parent ids for request {}",
                self.request_id
            )));
        }
        let _ = self.parent.set(parent);
        Ok(())
    }

    pub fn parent(&self) -> Option<&TransportParent> {
        self.parent.get()
    }

    pub async fn command(&self, command: TransportCommand) -> Result<()> {
        self.commands
            .send(command)
            .await
            .map_err(|_| Error::RunNotFound(self.request_id.clone()))
    }

    pub async fn disconnect(&self) {
        let _ = self.commands.send(TransportCommand::Disconnect).await;
    }

    pub fn subscribe(&self) -> tokio::sync::mpsc::UnboundedReceiver<Bytes> {
        self.output.subscribe()
    }

    pub fn emit_frame(&self, frame: Bytes) -> bool {
        self.output.emit(frame)
    }

    pub fn emit(&self, message: &pb::AgentServerMessage) -> Result<()> {
        if self.emit_frame(connect::encode_message(message)?) {
            Ok(())
        } else {
            Err(Error::RunNotFound(self.request_id.clone()))
        }
    }

    pub(crate) fn close_output(&self) -> bool {
        self.output.close()
    }

    pub(crate) fn trace(&self) -> Option<&CursorTraceRecorder> {
        self.trace.enabled().then_some(&self.trace)
    }

    pub(crate) fn admit(&self) -> Result<TransportAdmission> {
        self.lifecycle
            .admit()
            .ok_or_else(|| Error::RunNotFound(self.request_id.clone()))
    }

    pub(crate) fn disconnect_token(&self) -> CancellationToken {
        self.disconnect.clone()
    }

    pub(crate) fn mark_disconnected(&self) {
        self.disconnect.cancel();
    }
}

pub struct OrderedInbox<T> {
    next: i64,
    pending: BTreeMap<i64, T>,
}

impl<T> OrderedInbox<T> {
    pub fn starting_at(next: i64) -> Self {
        Self {
            next,
            pending: BTreeMap::new(),
        }
    }

    pub fn push(&mut self, seqno: i64, value: T) -> Vec<(i64, T)> {
        if seqno < self.next || self.pending.contains_key(&seqno) {
            return Vec::new();
        }
        self.pending.insert(seqno, value);
        let mut ready = Vec::new();
        while let Some(value) = self.pending.remove(&self.next) {
            ready.push((self.next, value));
            self.next = self.next.saturating_add(1);
        }
        ready
    }
}

#[derive(Default)]
pub struct OutputHub {
    state: parking_lot::Mutex<OutputState>,
}

#[derive(Default)]
struct OutputState {
    history: Vec<Bytes>,
    subscribers: Vec<mpsc::UnboundedSender<Bytes>>,
    closed: bool,
}

impl OutputHub {
    pub fn emit(&self, frame: Bytes) -> bool {
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }

        state
            .subscribers
            .retain(|subscriber| subscriber.send(frame.clone()).is_ok());
        if state.subscribers.is_empty() {
            state.history.push(frame);
        }
        true
    }

    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<Bytes> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = self.state.lock();
        for frame in state.history.drain(..) {
            let _ = sender.send(frame);
        }
        if !state.closed {
            state.subscribers.push(sender);
        }
        receiver
    }

    pub fn close(&self) -> bool {
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }
        state.closed = true;
        state.subscribers.clear();
        drop(state);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransportState {
    Open,
    Closing,
    Draining,
    Closed,
}

#[derive(Clone)]
pub(crate) struct TransportLifecycle {
    inner: Arc<LifecycleInner>,
}

struct LifecycleInner {
    state: parking_lot::Mutex<LifecycleState>,
    admissions_drained: Notify,
    closed: Notify,
}

struct LifecycleState {
    state: TransportState,
    admissions: usize,
}

pub(crate) struct TransportAdmission {
    inner: Arc<LifecycleInner>,
}

impl TransportLifecycle {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(LifecycleInner {
                state: parking_lot::Mutex::new(LifecycleState {
                    state: TransportState::Open,
                    admissions: 0,
                }),
                admissions_drained: Notify::new(),
                closed: Notify::new(),
            }),
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.inner.state.lock().state == TransportState::Open
    }

    pub(crate) fn admit(&self) -> Option<TransportAdmission> {
        let mut lifecycle = self.inner.state.lock();
        if lifecycle.state != TransportState::Open {
            return None;
        }
        lifecycle.admissions += 1;
        Some(TransportAdmission {
            inner: self.inner.clone(),
        })
    }

    pub(crate) fn begin_close(&self) {
        let mut lifecycle = self.inner.state.lock();
        if lifecycle.state != TransportState::Open {
            return;
        }
        lifecycle.state = TransportState::Closing;
        let drained = lifecycle.admissions == 0;
        drop(lifecycle);
        if drained {
            self.inner.admissions_drained.notify_waiters();
        }
    }

    pub(crate) fn admissions_drained(&self) -> bool {
        self.inner.state.lock().admissions == 0
    }

    pub(crate) async fn wait_admissions_drained(&self) {
        loop {
            let notified = self.inner.admissions_drained.notified();
            if self.inner.state.lock().admissions == 0 {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn mark_draining(&self) {
        let mut lifecycle = self.inner.state.lock();
        if lifecycle.state == TransportState::Closing && lifecycle.admissions == 0 {
            lifecycle.state = TransportState::Draining;
        }
    }

    pub(crate) fn reopen(&self) {
        let mut lifecycle = self.inner.state.lock();
        if matches!(
            lifecycle.state,
            TransportState::Closing | TransportState::Draining
        ) {
            lifecycle.state = TransportState::Open;
        }
    }

    pub(crate) fn close(&self) {
        let mut lifecycle = self.inner.state.lock();
        if lifecycle.state == TransportState::Closed {
            return;
        }
        lifecycle.state = TransportState::Closed;
        drop(lifecycle);
        self.inner.closed.notify_waiters();
    }

    pub(crate) async fn wait_closed(&self) {
        loop {
            let notified = self.inner.closed.notified();
            if self.inner.state.lock().state == TransportState::Closed {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for TransportAdmission {
    fn drop(&mut self) {
        let mut lifecycle = self.inner.state.lock();
        lifecycle.admissions = lifecycle.admissions.saturating_sub(1);
        let drained = lifecycle.state == TransportState::Closing && lifecycle.admissions == 0;
        drop(lifecycle);
        if drained {
            self.inner.admissions_drained.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TransportLifecycle, TransportState};

    #[test]
    fn subscriptions_only_replay_undelivered_frames() {
        let hub = super::OutputHub::default();
        hub.emit("first".into());
        let mut first = hub.subscribe();
        assert_eq!(first.try_recv().unwrap(), "first");
        hub.emit("live".into());
        assert_eq!(first.try_recv().unwrap(), "live");
        drop(first);
        hub.emit("gap".into());
        let mut next = hub.subscribe();
        assert_eq!(next.try_recv().unwrap(), "gap");
        assert!(next.try_recv().is_err());
    }

    #[tokio::test]
    async fn closing_waits_for_existing_admissions() {
        let lifecycle = TransportLifecycle::new();
        let admission = lifecycle.admit().unwrap();
        lifecycle.begin_close();
        assert!(lifecycle.admit().is_none());
        drop(admission);
        lifecycle.wait_admissions_drained().await;
        lifecycle.mark_draining();
        assert_eq!(lifecycle.inner.state.lock().state, TransportState::Draining);
    }

    #[tokio::test]
    async fn an_admitted_continuation_reopens_the_transport() {
        let lifecycle = TransportLifecycle::new();
        let admission = lifecycle.admit().unwrap();
        lifecycle.begin_close();
        drop(admission);
        lifecycle.wait_admissions_drained().await;
        lifecycle.mark_draining();
        lifecycle.reopen();

        assert_eq!(lifecycle.inner.state.lock().state, TransportState::Open);
        assert!(lifecycle.admit().is_some());
    }
}
