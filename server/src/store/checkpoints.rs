//! Persists immutable internal Conversation checkpoints.
use sha2::{Digest, Sha256};
use sqlx::{Row, Sqlite, Transaction};

use crate::{
    model::{CanonicalMessage, CheckpointId, ConversationId, RunId},
    Error, Result,
};

use super::{now_ms, Store};

impl Store {
    pub async fn ensure_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<CheckpointId> {
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let checkpoint = Self::ensure_conversation_tx(&mut tx, conversation_id).await?;
        tx.commit().await?;
        Ok(checkpoint)
    }

    pub async fn load_checkpoint_messages(
        &self,
        checkpoint_id: CheckpointId,
    ) -> Result<Vec<CanonicalMessage>> {
        Self::read_messages(&self.pool, checkpoint_id.0).await
    }

    pub async fn checkpoint_parent(
        &self,
        checkpoint_id: CheckpointId,
    ) -> Result<Option<CheckpointId>> {
        let parent = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT parent_checkpoint_id FROM conversation_checkpoints WHERE checkpoint_id = ?",
        )
        .bind(checkpoint_id.0)
        .fetch_optional(&self.pool)
        .await?
        .flatten()
        .map(CheckpointId);
        Ok(parent)
    }

    pub async fn load_current_messages(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<CanonicalMessage>> {
        let Some(checkpoint_id) = sqlx::query_scalar::<_, i64>(
            "SELECT current_checkpoint_id FROM conversations WHERE conversation_id = ?",
        )
        .bind(conversation_id.as_str())
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(Vec::new());
        };
        self.load_checkpoint_messages(CheckpointId(checkpoint_id))
            .await
    }

    pub async fn match_checkpoint_prefix(
        &self,
        conversation_id: &ConversationId,
        base_checkpoint_id: CheckpointId,
        additions: &[CanonicalMessage],
    ) -> Result<(CheckpointId, usize)> {
        let mut checkpoint = base_checkpoint_id;
        let mut digest: Vec<u8> = sqlx::query_scalar(
            "SELECT state_digest FROM conversation_checkpoints WHERE checkpoint_id = ?",
        )
        .bind(checkpoint.0)
        .fetch_one(&self.pool)
        .await?;
        for (index, addition) in additions.iter().enumerate() {
            digest = extend_digest(&digest, serde_json::to_string(addition)?.as_bytes());
            let child = sqlx::query_scalar::<_, i64>(
                "SELECT checkpoint_id FROM conversation_checkpoints
                 WHERE conversation_id = ? AND parent_checkpoint_id = ? AND state_digest = ?",
            )
            .bind(conversation_id.as_str())
            .bind(checkpoint.0)
            .bind(digest.as_slice())
            .fetch_optional(&self.pool)
            .await?
            .map(CheckpointId);
            let Some(child) = child else {
                return Ok((checkpoint, index));
            };
            checkpoint = child;
        }
        Ok((checkpoint, additions.len()))
    }

    pub async fn import_checkpoint(
        &self,
        conversation_id: &ConversationId,
        messages: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        let (digest, payloads) = encode(&Sha256::digest([]), messages)?;
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = Self::ensure_conversation_tx(&mut tx, conversation_id).await?;
        if let Some(existing) = sqlx::query_scalar::<_, i64>(
            "SELECT checkpoint_id FROM conversation_checkpoints
             WHERE conversation_id = ? AND state_digest = ?",
        )
        .bind(conversation_id.as_str())
        .bind(digest.as_slice())
        .fetch_optional(&mut *tx)
        .await?
        {
            tx.commit().await?;
            return Ok(CheckpointId(existing));
        }

        let current_messages = Self::read_messages(&mut *tx, current.0).await?;
        let (parent, additions) = if messages.starts_with(&current_messages) {
            (current, &messages[current_messages.len()..])
        } else {
            let root: i64 = sqlx::query_scalar(
                "SELECT checkpoint_id FROM conversation_checkpoints
                 WHERE conversation_id = ? AND parent_checkpoint_id IS NULL",
            )
            .bind(conversation_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            (CheckpointId(root), messages)
        };
        let checkpoint = Self::insert_checkpoint_tx(
            &mut tx,
            conversation_id,
            parent,
            additions,
            digest,
            &payloads[messages.len() - additions.len()..],
        )
        .await?;
        tx.commit().await?;
        Ok(checkpoint)
    }

    pub async fn append_checkpoint(
        &self,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        additions: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        if additions.is_empty() {
            return Ok(expected);
        }
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let checkpoint =
            Self::append_checkpoint_tx(&mut tx, conversation_id, run_id, expected, additions)
                .await?;
        tx.commit().await?;
        Ok(checkpoint)
    }

    pub async fn replace_checkpoint(
        &self,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        messages: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        let (digest, payloads) = encode(&Sha256::digest([]), messages)?;
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::require_active_head_tx(&mut tx, conversation_id, run_id, expected).await?;
        let root: i64 = sqlx::query_scalar(
            "SELECT checkpoint_id FROM conversation_checkpoints
             WHERE conversation_id = ? AND parent_checkpoint_id IS NULL",
        )
        .bind(conversation_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let checkpoint = Self::insert_checkpoint_tx(
            &mut tx,
            conversation_id,
            CheckpointId(root),
            messages,
            digest,
            &payloads,
        )
        .await?;
        Self::advance_head(&mut tx, conversation_id, run_id, expected, checkpoint).await?;
        tx.commit().await?;
        Ok(checkpoint)
    }

    pub async fn append_message_once(
        &self,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        message: &CanonicalMessage,
    ) -> Result<(CheckpointId, bool)> {
        // Only walk ancestors on an actual id collision. An identical message
        // on a sibling branch does not make this append a duplicate.
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT payload_json FROM messages WHERE conversation_id = ?
             AND (message_id = ? OR runtime_event_id = ?) AND EXISTS (
                WITH RECURSIVE lineage(id) AS (
                  VALUES (?) UNION ALL SELECT c.parent_checkpoint_id
                  FROM conversation_checkpoints c JOIN lineage l ON c.checkpoint_id = l.id
                )
                SELECT 1 FROM lineage l JOIN checkpoint_messages cm ON cm.checkpoint_id = l.id
                WHERE cm.message_id = messages.message_id
             )",
        )
        .bind(conversation_id.as_str())
        .bind(&message.message_id)
        .bind(&message.runtime_event_id)
        .bind(expected.0)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(existing) = existing {
            return if serde_json::from_str::<CanonicalMessage>(&existing)? == *message {
                Ok((expected, false))
            } else {
                Err(Error::Store(format!(
                    "message id or runtime event reused with different content: {}",
                    message.message_id
                )))
            };
        }
        Ok((
            self.append_checkpoint(
                conversation_id,
                run_id,
                expected,
                std::slice::from_ref(message),
            )
            .await?,
            true,
        ))
    }

    pub(crate) async fn append_checkpoint_tx(
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        additions: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        let parent: Vec<u8> = sqlx::query_scalar(
            "SELECT state_digest FROM conversation_checkpoints WHERE checkpoint_id = ?",
        )
        .bind(expected.0)
        .fetch_one(&mut **tx)
        .await?;
        let (digest, payloads) = encode(&parent, additions)?;
        Self::require_active_head_tx(tx, conversation_id, run_id, expected).await?;
        if sqlx::query_scalar::<_, i64>(
            "SELECT checkpoint_id FROM conversation_checkpoints
             WHERE conversation_id = ? AND state_digest = ?",
        )
        .bind(conversation_id.as_str())
        .bind(digest.as_slice())
        .fetch_optional(&mut **tx)
        .await?
        .is_some()
        {
            return Err(Error::Store(
                "active append would reuse an existing checkpoint instead of creating a child"
                    .into(),
            ));
        }
        let checkpoint =
            Self::insert_checkpoint_tx(tx, conversation_id, expected, additions, digest, &payloads)
                .await?;
        Self::advance_head(tx, conversation_id, run_id, expected, checkpoint).await?;
        Ok(checkpoint)
    }

    async fn advance_head(
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        checkpoint: CheckpointId,
    ) -> Result<()> {
        let updated = sqlx::query(
            "UPDATE conversations SET current_checkpoint_id = ?, updated_at_ms = ?
             WHERE conversation_id = ? AND current_checkpoint_id = ? AND active_run_id = ?",
        )
        .bind(checkpoint.0)
        .bind(now_ms())
        .bind(conversation_id.as_str())
        .bind(expected.0)
        .bind(run_id.as_str())
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err(Error::Store(format!(
                "lost active ownership while appending checkpoint for run {run_id}"
            )));
        }
        sqlx::query("UPDATE runs SET head_checkpoint_id = ?, updated_at_ms = ? WHERE run_id = ?")
            .bind(checkpoint.0)
            .bind(now_ms())
            .bind(run_id.as_str())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn insert_checkpoint_tx(
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &ConversationId,
        parent: CheckpointId,
        additions: &[CanonicalMessage],
        digest: Vec<u8>,
        payloads: &[String],
    ) -> Result<CheckpointId> {
        for (message, payload) in additions.iter().zip(payloads) {
            Self::put_message_tx(tx, conversation_id, message, payload).await?;
        }
        let checkpoint = sqlx::query(
            "INSERT INTO conversation_checkpoints
             (conversation_id, parent_checkpoint_id, state_digest, created_at_ms)
             VALUES (?, ?, ?, ?)",
        )
        .bind(conversation_id.as_str())
        .bind(parent.0)
        .bind(digest.as_slice())
        .bind(now_ms())
        .execute(&mut **tx)
        .await?
        .last_insert_rowid();
        for (ordinal, message) in additions.iter().enumerate() {
            sqlx::query(
                "INSERT INTO checkpoint_messages(checkpoint_id, ordinal, conversation_id, message_id)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(checkpoint)
            .bind(ordinal as i64)
            .bind(conversation_id.as_str())
            .bind(&message.message_id)
            .execute(&mut **tx)
            .await?;
        }
        Ok(CheckpointId(checkpoint))
    }
}

fn extend_digest(parent: &[u8], bytes: &[u8]) -> Vec<u8> {
    Sha256::new()
        .chain_update(parent)
        .chain_update(bytes)
        .finalize()
        .to_vec()
}

// Chain each message separately so importing a batch and appending it one
// message at a time identify the same conversation state.
fn encode(parent: &[u8], messages: &[CanonicalMessage]) -> Result<(Vec<u8>, Vec<String>)> {
    let mut digest = parent.to_vec();
    let mut payloads = Vec::with_capacity(messages.len());
    for message in messages {
        let payload = serde_json::to_string(message)?;
        digest = extend_digest(&digest, payload.as_bytes());
        payloads.push(payload);
    }
    Ok((digest, payloads))
}
impl Store {
    pub async fn message(
        &self,
        conversation_id: &ConversationId,
        message_id: &str,
    ) -> Result<Option<CanonicalMessage>> {
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT payload_json FROM messages WHERE conversation_id = ? AND message_id = ?",
        )
        .bind(conversation_id.as_str())
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await?;
        payload
            .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
            .transpose()
    }

    pub(crate) async fn put_message_tx(
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &ConversationId,
        message: &CanonicalMessage,
        payload: &str,
    ) -> Result<()> {
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO messages
             (conversation_id, message_id, role, origin, payload_json, runtime_event_id, created_at_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(conversation_id.as_str())
        .bind(&message.message_id)
        .bind(role_name(&message.role))
        .bind(origin_name(&message.origin))
        .bind(payload)
        .bind(&message.runtime_event_id)
        .bind(now_ms())
        .execute(&mut **tx)
        .await?
        .rows_affected()
            == 1;
        if inserted {
            return Ok(());
        }

        let existing: Option<String> = sqlx::query_scalar(
            "SELECT payload_json FROM messages
             WHERE conversation_id = ? AND (message_id = ? OR runtime_event_id = ?)",
        )
        .bind(conversation_id.as_str())
        .bind(&message.message_id)
        .bind(&message.runtime_event_id)
        .fetch_optional(&mut **tx)
        .await?;
        match existing {
            Some(existing) if existing == payload => Ok(()),
            Some(_) => Err(Error::Store(format!(
                "message id or runtime event reused with different content: {}",
                message.message_id
            ))),
            None => Err(Error::Store(format!(
                "message insert was ignored without an existing object: {}",
                message.message_id
            ))),
        }
    }

    pub(crate) async fn read_messages<'a>(
        executor: impl sqlx::Executor<'a, Database = Sqlite>,
        checkpoint_id: i64,
    ) -> Result<Vec<CanonicalMessage>> {
        let rows = sqlx::query(
            "WITH RECURSIVE lineage(checkpoint_id, parent_checkpoint_id, depth) AS (
                 SELECT checkpoint_id, parent_checkpoint_id, 0
                 FROM conversation_checkpoints WHERE checkpoint_id = ?
                 UNION ALL
                 SELECT r.checkpoint_id, r.parent_checkpoint_id, lineage.depth + 1
                 FROM conversation_checkpoints r
                 JOIN lineage ON r.checkpoint_id = lineage.parent_checkpoint_id
             )
             SELECT m.payload_json
             FROM lineage
             JOIN checkpoint_messages rm ON rm.checkpoint_id = lineage.checkpoint_id
             JOIN messages m
               ON m.conversation_id = rm.conversation_id AND m.message_id = rm.message_id
             ORDER BY lineage.depth DESC, rm.ordinal ASC",
        )
        .bind(checkpoint_id)
        .fetch_all(executor)
        .await?;
        rows.into_iter()
            .map(|row| serde_json::from_str(row.get::<&str, _>(0)).map_err(Into::into))
            .collect()
    }
}

fn role_name(role: &crate::model::Role) -> &'static str {
    match role {
        crate::model::Role::System => "system",
        crate::model::Role::User => "user",
        crate::model::Role::Assistant => "assistant",
        crate::model::Role::Tool => "tool",
    }
}

fn origin_name(origin: &crate::model::Origin) -> &'static str {
    match origin {
        crate::model::Origin::Prompt => "prompt",
        crate::model::Origin::User => "user",
        crate::model::Origin::Runtime => "runtime",
        crate::model::Origin::Assistant => "assistant",
        crate::model::Origin::Tool => "tool",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Origin, Role};

    #[test]
    fn batch_and_incremental_digests_match() {
        let messages = [
            CanonicalMessage::text("1", Role::User, Origin::User, "甲"),
            CanonicalMessage::text("2", Role::Assistant, Origin::Assistant, "乙"),
        ];
        let root = Sha256::digest([]);
        let (batch, encoded) = encode(&root, &messages).unwrap();
        let (parent, _) = encode(&root, &messages[..1]).unwrap();
        let (child, _) = encode(&parent, &messages[1..]).unwrap();
        assert_eq!(batch, child);
        assert_eq!(batch, extend_digest(&parent, encoded[1].as_bytes()));
        assert_ne!(batch, encode(&root, &messages[1..]).unwrap().0);
    }
}
