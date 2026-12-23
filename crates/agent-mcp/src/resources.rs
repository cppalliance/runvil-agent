//! Read-only MCP resources (`resources/list`, `resources/templates/list`,
//! `resources/read`) backed by `Host::help`, `docs/model-card.md`, and
//! masked `agent-auth` role/provider status.

use agent_auth::CredentialStore;
use agent_host::PluginOptions;
use serde_json::{Value, json};

const MODEL_CARD: &str = include_str!("../../../docs/model-card.md");

/// Static resource entries returned by `resources/list` (kept compact for IDE
/// `@`-mention pickers).
#[must_use]
pub(crate) fn list_resources() -> Value {
    json!({
        "resources": [
            {
                "uri": "runvil://docs/index",
                "name": "Runvil Help Index",
                "description": "Live index of Runvil Engine, CLI, Pack, and tool documentation scopes.",
                "mimeType": "text/markdown"
            },
            {
                "uri": "runvil://docs/model-card",
                "name": "Runvil Authoring & Debug Card",
                "description": "Compact Runvil prompt authoring, static check, and journal replay quick-start card.",
                "mimeType": "text/markdown"
            },
            {
                "uri": "runvil://models/roles",
                "name": "Runvil Model Role Bindings",
                "description": "Active default/strong/fast/small/creative role bindings and configured provider summary (masked hints only).",
                "mimeType": "application/json"
            }
        ]
    })
}

/// Parameterized URI templates returned by `resources/templates/list`.
#[must_use]
pub(crate) fn list_resource_templates() -> Value {
    json!({
        "resourceTemplates": [
            {
                "uriTemplate": "runvil://docs/{topic}",
                "name": "Runvil Documentation Scope",
                "description": "Live Markdown manual for any Runvil help scope (all, cli, engine, engine/models, web, urls, lexical, std/read).",
                "mimeType": "text/markdown"
            }
        ]
    })
}

/// Reads one `runvil://` resource URI. Returns `(mime_type, text)` or a
/// descriptive error string.
pub(crate) async fn read_resource(
    uri: &str,
    no_keyring: bool,
) -> Result<(&'static str, String), String> {
    if uri == "runvil://docs/model-card" {
        return Ok(("text/markdown", String::from(MODEL_CARD)));
    }
    if uri == "runvil://docs/index" {
        let md = render_doc_blocking(Vec::new()).await?;
        return Ok(("text/markdown", md));
    }
    if let Some(topic) = uri.strip_prefix("runvil://docs/") {
        let trimmed = topic.trim().trim_matches('/');
        if trimmed.is_empty() {
            let md = render_doc_blocking(Vec::new()).await?;
            return Ok(("text/markdown", md));
        }
        let md = render_doc_blocking(vec![trimmed.to_owned()]).await?;
        return Ok(("text/markdown", md));
    }
    if uri == "runvil://models/roles" {
        let payload = read_roles_summary(no_keyring)?;
        let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| String::from("{}"));
        return Ok(("application/json", text));
    }
    Err(format!(
        "unknown resource URI `{uri}` (expected `runvil://docs/index`, `runvil://docs/model-card`, `runvil://docs/{{topic}}`, or `runvil://models/roles`)"
    ))
}

async fn render_doc_blocking(topics: Vec<String>) -> Result<String, String> {
    tokio::task::spawn_blocking(move || agent_host::render_help(&PluginOptions::default(), &topics))
        .await
        .map_err(|err| format!("doc worker failed: {err}"))?
        .map_err(|failure| {
            let diag = agent_host::Diagnostic::from_host_failure(&failure);
            diag.render_text(failure.redactor())
        })
}

fn read_roles_summary(no_keyring: bool) -> Result<Value, String> {
    if no_keyring {
        return Ok(json!({
            "storage": "disabled (--no-keyring)",
            "roles": {},
            "configured_providers": [],
        }));
    }
    let store = CredentialStore::open_default();
    let roles = store.roles().map_err(|err| err.to_string())?;
    let statuses = store.list_status().map_err(|err| err.to_string())?;
    let configured: Vec<Value> = statuses
        .into_iter()
        .filter(|row| row.source != agent_auth::CredentialSource::Unset)
        .map(|row| {
            json!({
                "id": row.id,
                "display_name": row.display_name,
                "source": row.source,
                "hint": row.hint,
                "effective_base_url": row.effective_base_url,
            })
        })
        .collect();
    Ok(json!({
        "storage": store.storage_kind().label(),
        "roles": roles,
        "configured_providers": configured,
    }))
}
