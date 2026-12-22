-- Reverse traversal includes SQLite's implicit rowid tie-breaker in descending order.
CREATE INDEX IF NOT EXISTS llm_calls_conversation_created ON llm_calls(conversation_id, created_at_ms);
CREATE INDEX IF NOT EXISTS cursor_run_traces_route_received ON cursor_run_traces(route, received_at_ms DESC);
