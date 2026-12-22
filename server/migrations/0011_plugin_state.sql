-- Native auth-provider accounts and synced model catalogs, replacing the
-- per-plugin JSON files written by the Deno plugin sandbox.
CREATE TABLE IF NOT EXISTS plugin_resources (
    plugin_id TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    resource_key TEXT NOT NULL,
    private_data_json TEXT NOT NULL,
    state_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (plugin_id, resource_type, resource_id),
    UNIQUE (plugin_id, resource_type, resource_key)
);

CREATE TABLE IF NOT EXISTS plugin_models (
    plugin_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    model_json TEXT NOT NULL,
    PRIMARY KEY (plugin_id, provider_id, model_id)
);
