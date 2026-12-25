//! Agent-owned launch facts. Archived endpoint identities are comparisons,
//! never connection strings, credentials or Plugin search paths.

use std::fmt::Write as _;

use harness_client::{DEFAULT_BRAVE_BASE_URL, Dialect};
use runvil::harness::RunModels;
use runvil::model::ModelId;
use runvil::{Error, ErrorCode, ErrorFact};
use runvil_client::{BaseUrl, Endpoint};
use runvil_journal::StopCondition;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use url::Url;

use super::broker::{self, ModelOptions};
use super::{ExecEnv, InputSource, TraceTarget};
use crate::progress::InferenceFailure;
use crate::trace::credential_env;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EndpointId {
    origin: String,
    route_id: String,
}

impl EndpointId {
    pub(super) fn new(url: &str) -> Result<Self, Error> {
        let parsed = Url::parse(url).map_err(|_| conflict("invalid endpoint URL"))?;
        let mut route_id = String::with_capacity(64);
        for byte in Sha256::digest(parsed.as_str().as_bytes()) {
            let _ = write!(route_id, "{byte:02x}");
        }
        Ok(Self {
            origin: parsed.origin().ascii_serialization(),
            // Path segments can be private. Still distinguish deployments
            // sharing the same origin, even on keyless local servers.
            route_id,
        })
    }

    pub(super) fn brave(options: &ModelOptions) -> Result<Self, Error> {
        let base = options
            .stored_brave_url
            .as_deref()
            .unwrap_or(DEFAULT_BRAVE_BASE_URL);
        let url = BaseUrl::new(base)?;
        Self::new(url.url())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Target {
    server: String,
    model: String,
    provider: String,
    dialect: Dialect,
    endpoint: EndpointId,
    deployment: Option<String>,
}

impl Target {
    pub(super) fn new(slug: &str, id: &ModelId, endpoint: &Endpoint) -> Result<Self, Error> {
        let (_, raw) = broker::direct_parts(slug).ok_or_else(|| conflict("invalid slug"))?;
        let deployment = (raw != id.name())
            .then(|| raw.split_once('/').map(|(name, _)| name.trim().to_owned()))
            .flatten();
        Ok(Self {
            server: id.server().to_owned(),
            model: id.name().to_owned(),
            provider: endpoint.provider().name.clone(),
            dialect: endpoint.dialect(),
            endpoint: EndpointId::new(endpoint.base_url().url())?,
            deployment,
        })
    }

    pub(super) fn matches(&self, id: &ModelId) -> bool {
        self.server == id.server() && self.model == id.name()
    }

    fn upstream(&self) -> String {
        self.deployment.as_ref().map_or_else(
            || self.model.clone(),
            |name| format!("{name}/{}", self.model),
        )
    }

    pub(super) fn slug(&self) -> Result<String, Error> {
        if let Some(name) = &self.deployment
            && (self.provider != "runpod"
                || name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        {
            return Err(conflict("invalid deployment"));
        }
        Ok(format!("{}/{}", self.server, self.upstream()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Routes {
    Offline,
    Direct {
        targets: Vec<Target>,
        brave: Option<EndpointId>,
    },
}

fn parse_http_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    // RunPod subdomain hosts embed private deployment IDs.
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if host.ends_with(".api.runpod.ai") || host.ends_with(".proxy.runpod.net") {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    (origin.len() <= 300).then_some(origin)
}

fn safe_provider_with(raw: &str, redactor: &crate::redact::Redactor) -> Option<String> {
    (!raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && redactor.redact_str(raw) == raw)
        .then(|| raw.to_owned())
}

fn is_deployment_host(segment: &str) -> bool {
    let host = segment
        .split_once(':')
        .map_or(segment, |(h, _)| h)
        .trim_end_matches('.');
    let lower = host.to_ascii_lowercase();
    lower.contains(".proxy.")
        || [".runpod.ai", ".runpod.net"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

fn is_scheme_free_host(segment: &str) -> bool {
    segment.contains('.')
        || segment.contains('@')
        || segment.contains(':')
        || segment.eq_ignore_ascii_case("localhost")
}

fn safe_model_with(raw: &str, redactor: &crate::redact::Redactor) -> Option<String> {
    if raw.is_empty() || raw.len() > 256 {
        return None;
    }
    let segments = raw.split('/').collect::<Vec<_>>();
    if segments.iter().any(|seg| is_deployment_host(seg)) {
        return None;
    }
    if segments.len() > 1
        && (is_scheme_free_host(segments[0])
            || segments
                .iter()
                .any(|seg| seg.to_ascii_lowercase().contains("runpod")))
    {
        return None;
    }
    if segments.iter().enumerate().any(|(idx, seg)| {
        seg.is_empty()
            || matches!(*seg, "." | "..")
            || (seg.eq_ignore_ascii_case("runpod") && idx + 2 < segments.len())
            || seg
                .rsplit_once('@')
                .is_some_and(|(lhs, _)| lhs.contains(':'))
            || !seg.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'+' | b'@')
            })
    }) {
        return None;
    }
    if redactor.redact_str(raw) != raw {
        return None;
    }
    Some(raw.to_owned())
}

pub(super) fn sanitize_selector_with(
    raw: &str,
    redactor: &crate::redact::Redactor,
) -> Option<String> {
    match sanitize_selector_parts_with(raw, redactor) {
        (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
        (Some(provider), None) => Some(provider),
        (None, _) => None,
    }
}

/// Returns a safe `<provider>/<model>` or `<provider>` label without secrets, paths, or deployments.
#[must_use]
pub fn sanitize_selector(raw: &str) -> Option<String> {
    sanitize_selector_with(raw, &crate::redact::Redactor::default())
}

pub(super) fn private_base_path(base_url: &str) -> Option<String> {
    let url = Url::parse(base_url).ok()?;
    let mut path = url.path().trim_end_matches('/');
    for suffix in ["/openai/v1", "/v1beta", "/v1", "/v2"] {
        if let Some(prefix) = path.strip_suffix(suffix) {
            path = prefix;
            break;
        }
    }
    (path.len() > 1).then(|| path.to_owned())
}

/// Adds unsafe selectors and private URL suffixes from `error` to `redactor`.
pub fn redact_error_secrets(error: &Error, redactor: &mut crate::redact::Redactor) {
    let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
    if matches!(
        reason,
        Some("provider_auth" | "provider_rejected_key" | "provider_empty_key" | "provider_config")
    ) && let Some(path) = error.facts.get(&ErrorFact::Path).and_then(Value::as_str)
        && sanitize_selector(path).as_deref() != Some(path)
        && path.contains('/')
    {
        redactor.add_secret(path);
    }
    let mut rest = error.message.as_str();
    while let Some(pos) = {
        let lower = rest.to_ascii_lowercase();
        match (lower.find("https://"), lower.find("http://")) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    } {
        let after = &rest[pos..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '`' | '<' | '>' | '{' | '}'))
            .unwrap_or(after.len());
        let mut token = after[..end].trim_end_matches([')', '\'', '.', ',', ';']);
        if !token.contains("::") {
            token = token.trim_end_matches(']');
        }
        if let Some(origin) = parse_http_origin(token) {
            match token.strip_prefix(&origin) {
                Some(suffix) if suffix.len() > 1 => redactor.add_secret(suffix),
                Some(_) => {}
                None => redactor.add_secret(token),
            }
        } else if token.contains("://") {
            redactor.add_secret(token);
        }
        rest = &after[end..];
    }
    for raw in error
        .message
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '`' | '{' | '}'))
    {
        scan_error_token(raw, redactor);
    }
}

fn scan_error_token(raw: &str, redactor: &mut crate::redact::Redactor) {
    let mut token = raw.trim_matches(['(', '<', ')', '>', '.', ',', ';', '"', '\'', '`', '{', '}']);
    if !token.contains("::") {
        token = token.trim_matches(['[', ']']);
    }
    if token.is_empty() || token.contains("://") {
        return;
    }
    let host_prefix = token.split('/').next().unwrap_or(token);
    if is_deployment_host(host_prefix) {
        redactor.add_secret(token);
        return;
    }
    if let Some((userinfo, host)) = token.rsplit_once('@')
        && !host.is_empty()
        && let Some((_, secret)) = userinfo.split_once(':')
        && !secret.is_empty()
    {
        redactor.add_secret(token);
    }
}

fn sanitize_selector_parts_with(
    selector: &str,
    redactor: &crate::redact::Redactor,
) -> (Option<String>, Option<String>) {
    let Some((raw_provider, raw_model)) = broker::direct_parts(selector) else {
        return (None, None);
    };
    let Some(provider) = safe_provider_with(raw_provider, redactor) else {
        return (None, None);
    };
    let model = if provider.eq_ignore_ascii_case("runpod") && raw_model.contains('/') {
        None
    } else {
        safe_model_with(raw_model, redactor)
    };
    (Some(provider), model)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TraceRoute {
    pub(crate) endpoint: Option<String>,
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) origin: Option<String>,
}

pub(crate) fn build_inference_failure(
    op: &'static str,
    route: TraceRoute,
    error: &Error,
) -> InferenceFailure {
    let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
    InferenceFailure {
        op: String::from(op),
        endpoint: route.endpoint,
        provider: route.provider,
        model: route.model,
        origin: route.origin,
        code: String::from(error.code.tag()),
        reason: reason.map(str::to_owned),
        credential_env: credential_env(error, reason).map(str::to_owned),
    }
}

pub(crate) fn setup_inference_failure(error: &Error) -> Option<InferenceFailure> {
    let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
    let is_inference_setup = matches!(
        reason,
        Some(
            "provider_auth"
                | "provider_rejected_key"
                | "provider_empty_key"
                | "provider_config"
                | "credential_store"
        )
    ) || matches!(
        error.code,
        ErrorCode::Unavailable
            | ErrorCode::Transport
            | ErrorCode::Timeout
            | ErrorCode::ModelRequired
    );
    if !is_inference_setup {
        return None;
    }
    let default_redactor = crate::redact::Redactor::default();
    let (endpoint, model) = if matches!(
        reason,
        Some("provider_auth" | "provider_rejected_key" | "provider_empty_key" | "provider_config")
    ) {
        error
            .facts
            .get(&ErrorFact::Path)
            .and_then(Value::as_str)
            .map_or((None, None), |path| {
                sanitize_selector_parts_with(path, &default_redactor)
            })
    } else {
        (None, None)
    };
    let provider = endpoint.as_deref().map(canonical_provider_for_endpoint);
    Some(build_inference_failure(
        "setup",
        TraceRoute {
            endpoint,
            provider,
            model,
            origin: None,
        },
        error,
    ))
}

fn canonical_provider_for_endpoint(endpoint: &str) -> String {
    if endpoint.eq_ignore_ascii_case("openai-responses") {
        return String::from("openai");
    }
    harness_client::provider_by_name(endpoint)
        .map_or_else(|| endpoint.to_owned(), |spec| spec.name.clone())
}

impl Target {
    pub(super) fn trace_parts(&self) -> TraceRoute {
        let default_redactor = crate::redact::Redactor::default();
        let model = if self.provider.eq_ignore_ascii_case("runpod")
            && self.deployment.is_none()
            && self.model.contains('/')
        {
            None
        } else {
            safe_model_with(&self.model, &default_redactor)
        };
        TraceRoute {
            endpoint: safe_provider_with(&self.server, &default_redactor),
            provider: safe_provider_with(&self.provider, &default_redactor),
            model,
            origin: parse_http_origin(&self.endpoint.origin),
        }
    }

    pub(crate) fn trace_json(&self) -> Value {
        let route = self.trace_parts();
        json!({
            "endpoint": route.endpoint,
            "provider": route.provider,
            "model": route.model,
            "origin": route.origin,
        })
    }
}

pub(super) fn conflict(detail: &str) -> Error {
    Error::setup(
        "replay_route",
        format!("incompatible replay route: {detail}"),
    )
    .with_prose("Use the recorded endpoint and roles or fork at record zero to select new models.")
}

impl Routes {
    /// Trace only the origin. API path segments can contain credentials,
    /// and an archived identity is never trusted as a connection string.
    pub(super) fn trace_origin(&self) -> Option<String> {
        let endpoint = match self {
            Self::Direct { targets, .. } => &targets.first()?.endpoint,
            Self::Offline => return None,
        };
        parse_http_origin(&endpoint.origin)
    }

    pub(super) fn trace_target(&self, id: &ModelId) -> Option<TraceRoute> {
        match self {
            Self::Offline => None,
            Self::Direct { targets, .. } => {
                let target = targets.iter().find(|t| t.matches(id))?;
                Some(target.trace_parts())
            }
        }
    }

    #[must_use]
    pub(crate) fn trace_summary(&self) -> Value {
        match self {
            Self::Offline => json!({ "route": "offline" }),
            Self::Direct { targets, .. } => {
                let items = targets.iter().map(Target::trace_json).collect::<Vec<_>>();
                json!({
                    "route": "direct",
                    "targets": items,
                })
            }
        }
    }

    pub(super) fn restore(
        agent: &Value,
        (roles, catalog): &RunModels,
        options: &ModelOptions,
    ) -> Result<(Self, Option<ModelId>), Error> {
        if agent["version"] != 1 {
            return Err(conflict("missing or unsupported Agent metadata"));
        }
        let routes: Self = serde_json::from_value(agent["routes"].clone())
            .map_err(|_| conflict("invalid saved routes"))?;
        match &routes {
            Self::Direct { targets, .. } => {
                if targets.is_empty()
                    || targets.len() != catalog.models().len()
                    || catalog.models().iter().any(|info| {
                        targets
                            .iter()
                            .filter(|target| target.matches(info.id()))
                            .count()
                            != 1
                    })
                {
                    return Err(conflict("missing or ambiguous direct deployment"));
                }
            }
            Self::Offline if !catalog.models().is_empty() => {
                return Err(conflict("invalid offline catalog"));
            }
            Self::Offline => {}
        }
        for (role, raw) in broker::parse_role_entries(&options.role_models)? {
            if !roles
                .get(&role)
                .is_some_and(|info| routes.accepts(info.id(), &raw))
            {
                return Err(conflict(&format!("{} role changed", role.as_str())));
            }
        }
        // An explicit default role may have shadowed a different selection.
        // Pass the exact requested identity to Session, which compares both
        // the original selection and the effective default before startup.
        let selected = options
            .model
            .as_ref()
            .map(|raw| {
                catalog
                    .models()
                    .iter()
                    .find(|info| routes.accepts(info.id(), raw))
                    .map(|info| info.id().clone())
                    .ok_or_else(|| conflict("model selection changed"))
            })
            .transpose()?;
        Ok((routes, selected))
    }

    fn accepts(&self, id: &ModelId, raw: &str) -> bool {
        match self {
            Self::Direct { targets, .. } => {
                broker::direct_parts(raw).is_some_and(|(server, model)| {
                    server.eq_ignore_ascii_case(id.server())
                        && targets
                            .iter()
                            .any(|target| target.matches(id) && target.upstream() == model)
                })
            }
            Self::Offline => false,
        }
    }
}

fn breakpoint(stop: &StopCondition) -> Value {
    match stop {
        StopCondition::BeforeSection { section, task_id } => {
            json!({"before": section, "task": task_id})
        }
        StopCondition::AfterSection { section, task_id } => {
            json!({"after": section, "task": task_id})
        }
        StopCondition::NextSection { task_id } => json!({"next_section": true, "task": task_id}),
        StopCondition::NextEffect { task_id } => json!({"next_effect": true, "task": task_id}),
        StopCondition::AfterRecords(n) => json!({"after_records": n}),
        _ => json!({"other": true}),
    }
}

pub(super) fn snapshot(env: &ExecEnv, routes: &Routes, search_rps: Option<f64>) -> Value {
    let req = &env.request;
    let pinned = env.jstate.pinned.is_some();
    let activated = matches!(routes, Routes::Direct { brave: Some(_), .. });
    let input = match &req.input {
        Some(InputSource::Inline(_)) => "inline",
        Some(InputSource::File(_)) => "file",
        Some(InputSource::Stdin) => "stdin",
        None if req.journal.replay.is_some() => "parent",
        None => "default",
    };
    let trace = req.trace.as_ref().map(|target| match target {
        TraceTarget::File(_) => "file",
        TraceTarget::Stderr => "stderr",
    });
    let plugins = &req.plugins;
    let workdir = req.workdir.is_some()
        || env
            .jstate
            .pinned
            .as_ref()
            .is_some_and(|parent| parent.agent["policy"]["vfs"] == "workdir");
    // Redact caller-controlled strings, not schema keys or typed route IDs.
    // A short local credential must not rewrite a child's pinned identities.
    let provenance = env.redactor.redact_json(&json!({
        "model": req.model.model,
        "roles": req.model.role_models,
        "stored_roles": req.model.stored_role_models,
    }));
    json!({
        "version": 1,
        "agent_version": env!("CARGO_PKG_VERSION"),
        "agent_built_at": crate::BUILT_AT,
        "routes": routes,
        "activation": {
            "catalog": if pinned { "recorded" } else { "fresh" },
            "credentials": env.hooks.runtime.credential_mode(),
            "offline": req.model.offline,
            "resources": if activated { vec![harness_client::WEB_SEARCH_RESOURCE] } else { vec![] },
            "search_rps": search_rps,
        },
        "provenance": {
            "prompt": if req.prompt.is_some() { "file" } else { "archive" },
            "input": input,
            "model": provenance["model"],
            "roles": provenance["roles"],
            "stored_roles": provenance["stored_roles"],
            "include_dirs": req.include_dirs.len(),
        },
        "policy": {
            "timeout_seconds": req.timeout,
            "workspace":super::workspace::grants(&req.origin),
            "vfs": if workdir { "workdir" } else { "memory" },
            "trace": trace,
            "output": if req.output.is_some() { "file" } else { "return" },
            "dump_store": req.journal.dump_store.is_some(),
            "breakpoint": req.journal.stop.as_ref().map(|stop| env.redactor.redact_json(&breakpoint(stop))),
        },
        "plugins": {
            "approvals": env.redactor.redact_json(&env.assets.plugins.approvals),
            "warnings": env.redactor.redact_json(&json!(env.assets.warnings)),
            "policy": {
                "no_user": plugins.no_user, "no_system": plugins.no_system,
                "no_default": plugins.no_default, "allowlist": plugins.files.len(),
                "directories": plugins.dirs.len(),
            },
        },
    })
}
