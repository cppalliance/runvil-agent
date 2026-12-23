//! Model, Gateway, multi-provider direct broker, key-scoped rate-pacer
//! sharing, and Brave Search broker resolution.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::env;
use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use harness_client::{
    DEFAULT_BRAVE_BASE_URL, Dialect, DirectBroker, DirectClient, ProviderSpec, RateLimit,
    WebSearchResource,
};
use runvil::effect::Round;
use runvil::harness::{InferenceBroker, OfflineBroker, PieceSink};
use runvil::model::{
    Completion, CompletionOptions, Message, ModelBinding, ModelCatalog, ModelId, ModelInfo,
    ModelRole,
};
use runvil::{BoxFuture, Error, ErrorCode, ErrorFact, ToolInfo};
use runvil_client::{Gateway, GatewayClient, GatewayEndpoint, SecretString, with_fact};
use runvil_journal::JournalError;
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::redact::Redactor;

const MAX_PACER_LEADERS: usize = 64;

/// Process-wide shared runtime state hoisted across concurrent
/// [`crate::execute_shared`] prompt runs:
/// - Key-scoped `DirectClient` pacer leaders (`(host_scope, sha256(api_key))`,
///   bounded to 64 LRU entries) so concurrent runs multiplex onto one
///   `TokenRatePacer` and `reqwest::Client` pool per key.
/// - Optional loopback direct Brave Search proxy (`POST /internal/web_search`),
///   activated only for direct runs that actually have a Brave key configured.
/// - In-process active SQLite journal path guard preventing intra-process
///   lock races when two concurrent runs target the same journal file.
#[derive(Clone, Default)]
pub struct SharedRuntime {
    pacer_leaders: Arc<Mutex<LruPacerPool>>,
    direct_web_search_proxy: Option<(String, SecretString)>,
    active_journals: Arc<Mutex<HashSet<PathBuf>>>,
}

#[derive(Default)]
struct LruPacerPool {
    entries: BTreeMap<(String, [u8; 32]), DirectClient>,
    order: VecDeque<(String, [u8; 32])>,
}

impl LruPacerPool {
    fn attach(&mut self, key: (String, [u8; 32]), client: DirectClient) -> DirectClient {
        if let Some(shared) = self
            .entries
            .get(&key)
            .map(|leader| client.clone().share_pacer_from(leader))
        {
            self.touch(&key);
            return shared;
        }
        if self.entries.len() >= MAX_PACER_LEADERS
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, client.clone());
        client
    }

    fn touch(&mut self, key: &(String, [u8; 32])) {
        if let Some(pos) = self.order.iter().position(|existing| existing == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
    }
}

impl fmt::Debug for SharedRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_journals = self
            .active_journals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("SharedRuntime")
            .field("pacer_leaders", &self.pacer_leader_count())
            .field("active_journals", &active_journals)
            .field(
                "has_direct_web_search_proxy",
                &self.direct_web_search_proxy.is_some(),
            )
            .finish()
    }
}

impl SharedRuntime {
    /// Creates an empty [`SharedRuntime`] pool.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures a loopback web-search proxy URL and bearer token used by
    /// direct runs that have Brave Search configured.
    #[must_use]
    pub fn with_direct_web_search_proxy(mut self, url: String, token: SecretString) -> Self {
        self.direct_web_search_proxy = Some((url, token));
        self
    }

    /// Number of distinct `(host, key_hash)` pacer leaders currently cached.
    #[must_use]
    pub fn pacer_leader_count(&self) -> usize {
        self.pacer_leaders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    pub(super) fn attach_pacer(
        &self,
        key: (String, [u8; 32]),
        client: DirectClient,
    ) -> DirectClient {
        self.pacer_leaders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .attach(key, client)
    }

    pub(super) fn direct_web_search_proxy(&self) -> Option<(&str, &SecretString)> {
        self.direct_web_search_proxy
            .as_ref()
            .map(|(url, tok)| (url.as_str(), tok))
    }

    pub(super) fn acquire_journal_path(
        &self,
        path: &Path,
    ) -> Result<JournalPathGuard, JournalError> {
        if path.as_os_str() == ":memory:" {
            return Ok(JournalPathGuard {
                set: Arc::clone(&self.active_journals),
                key: None,
            });
        }
        let key = normalize_journal_key(path);
        let mut guard = self
            .active_journals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !guard.insert(key.clone()) {
            return Err(JournalError::InUse);
        }
        Ok(JournalPathGuard {
            set: Arc::clone(&self.active_journals),
            key: Some(key),
        })
    }
}

pub(super) struct JournalPathGuard {
    set: Arc<Mutex<HashSet<PathBuf>>>,
    key: Option<PathBuf>,
}

impl Drop for JournalPathGuard {
    fn drop(&mut self) {
        if let Some(ref key) = self.key {
            let mut guard = self.set.lock().unwrap_or_else(PoisonError::into_inner);
            guard.remove(key);
        }
    }
}

fn normalize_journal_key(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

const MODEL_RECEIVE_TIMEOUT: Duration = Duration::from_secs(300);
const MODEL_MAX_RESPONSE_BYTES: NonZeroU64 = {
    let Some(bytes) = NonZeroU64::new(16 * 1024 * 1024) else {
        panic!("16 MiB response cap is non-zero");
    };
    bytes
};

/// Extra direct model endpoint (such as `unsloth`, `runpod`, or a user-defined
/// custom endpoint) registered outside `harness_client::ALL_PROVIDERS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomProviderSpec {
    /// Provider prefix in `--model <id>/<model>`.
    pub id: String,
    /// Wire dialect (`"openai"`, `"anthropic"`, `"gemini"`).
    pub dialect: String,
    /// Effective HTTP(S) base URL.
    pub base_url: String,
    /// Environment / keyring variable holding the API key.
    pub key_env: String,
}

/// Model routing, role bindings, and web-search configuration supplied by the caller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelOptions {
    /// Run with [`OfflineBroker`] (zero model calls).
    pub offline: bool,
    /// Explicit `--model` override (`<provider>/<model>` or gateway model id).
    pub model: Option<String>,
    /// Explicit `--role` CLI overrides (`role_name -> <provider>/<model>` or gateway model).
    pub role_models: BTreeMap<String, String>,
    /// Stored role bindings from the credential store (`role_name -> <provider>/<model>`).
    pub stored_role_models: BTreeMap<String, String>,
    /// Explicit `--gateway-url` override.
    pub gateway_url: Option<String>,
    /// Stored custom gateway URL override from the credential store.
    pub stored_gateway_url: Option<String>,
    /// Explicit `--gateway-key` bearer token override.
    pub gateway_key: Option<String>,
    /// Explicit `--brave-key` override for direct Brave Search.
    pub brave_key: Option<String>,
    /// Explicit `--search-rps` positive finite rate limit override.
    pub search_rps: Option<f64>,
    /// Stored direct-provider keys keyed by `spec.key_env` (`"GEMINI_API_KEY"`).
    pub provider_keys: BTreeMap<String, String>,
    /// Direct-provider base URL overrides keyed by canonical provider `name` (`"gemini"`).
    pub provider_urls: BTreeMap<String, String>,
    /// Extra direct model endpoints (`unsloth`, `runpod`, and custom endpoints).
    pub extra_providers: Vec<CustomProviderSpec>,
}

#[derive(Debug)]
struct ConfiguredGatewayBroker(GatewayClient);

#[derive(Debug)]
struct DirectEntry {
    broker: DirectBroker,
    key_env: String,
    slug: String,
}

/// Multi-provider direct broker routing each `Chat` round to its bound
/// `<provider>/<model>` client while sharing `TokenRatePacer` across identical
/// `(service_host, sha256(api_key))` credentials and isolating distinct keys.
#[derive(Debug)]
struct CompositeDirectBroker {
    by_model: BTreeMap<ModelId, DirectEntry>,
    by_server: BTreeMap<String, ModelId>,
}

impl CompositeDirectBroker {
    fn tag_error(error: Error, key_env: &str, slug: &str) -> Error {
        if error.code == ErrorCode::Unavailable
            && error.message.contains("did not accept the credentials")
        {
            let tagged = with_fact(error, ErrorFact::Reason, "provider_rejected_key");
            let tagged = with_fact(tagged, ErrorFact::Name, key_env);
            return with_fact(tagged, ErrorFact::Path, slug);
        }
        error
    }

    fn lookup(&self, id: &ModelId) -> Option<&DirectEntry> {
        self.by_model.get(id).or_else(|| {
            self.by_server
                .get(id.server())
                .and_then(|k| self.by_model.get(k))
        })
    }
}

impl InferenceBroker for CompositeDirectBroker {
    fn models(&self) -> BoxFuture<'static, Result<ModelCatalog, Error>> {
        let futs: Vec<_> = self
            .by_model
            .values()
            .map(|entry| entry.broker.models())
            .collect();
        Box::pin(async move {
            let mut infos: Vec<ModelInfo> = Vec::with_capacity(futs.len());
            for fut in futs {
                let sub = fut.await?;
                for info in sub.models() {
                    if !infos.iter().any(|existing| existing.id() == info.id()) {
                        infos.push(info.clone());
                    }
                }
            }
            ModelCatalog::new(infos)
        })
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn chat(
        &self,
        binding: ModelBinding,
        messages: Vec<Message>,
        tools: Vec<Arc<ToolInfo>>,
        options: CompletionOptions,
        round: Round,
        on_piece: Option<PieceSink>,
    ) -> BoxFuture<'static, Result<Box<Completion>, Error>> {
        let Some(entry) = self.lookup(binding.id()) else {
            let label = format!("{}/{}", binding.id().server(), binding.id().name());
            return Box::pin(async move {
                Err(Error::specific(
                    ErrorCode::Unavailable,
                    format!("no direct provider client configured for `{label}`"),
                ))
            });
        };
        let fut = entry
            .broker
            .chat(binding, messages, tools, options, round, on_piece);
        let key_env = entry.key_env.clone();
        let slug = entry.slug.clone();
        Box::pin(async move {
            fut.await
                .map_err(|err| Self::tag_error(err, &key_env, &slug))
        })
    }
}

pub(super) struct BrokerResolution {
    pub(super) broker: Arc<dyn InferenceBroker>,
    pub(super) selected_model: Option<ModelId>,
    pub(super) role_models: BTreeMap<ModelRole, ModelId>,
    pub(super) gateway_url: Option<String>,
}

impl InferenceBroker for ConfiguredGatewayBroker {
    fn models(&self) -> BoxFuture<'static, Result<ModelCatalog, Error>> {
        runvil_client::InferenceBroker::models(&self.0)
    }

    fn supports_streaming(&self) -> bool {
        runvil_client::InferenceBroker::supports_streaming(&self.0)
    }

    fn chat(
        &self,
        binding: ModelBinding,
        messages: Vec<Message>,
        tools: Vec<Arc<ToolInfo>>,
        options: CompletionOptions,
        round: Round,
        on_piece: Option<PieceSink>,
    ) -> BoxFuture<'static, Result<Box<Completion>, Error>> {
        runvil_client::InferenceBroker::chat(
            &self.0, binding, messages, tools, options, round, on_piece,
        )
    }
}

pub(super) async fn resolve_broker(
    options: &ModelOptions,
    raw_model: Option<String>,
    search_rps: Option<f64>,
    web_search_cell: &OnceLock<WebSearchResource>,
    redactor: &mut Redactor,
    runtime: Option<&SharedRuntime>,
) -> Result<BrokerResolution, Error> {
    let explicit_gateway_url = options
        .gateway_url
        .as_deref()
        .is_some_and(|value| !value.is_empty())
        || non_empty_env("RUNVIL_GATEWAY_URL").is_some();
    let stored_gateway_configured = options
        .stored_gateway_url
        .as_deref()
        .is_some_and(|value| !value.is_empty());
    let explicit_direct_cli = raw_model
        .as_deref()
        .is_some_and(|s| is_direct_slug(s, options))
        || options
            .role_models
            .values()
            .any(|s| is_direct_slug(s, options));
    let force_gateway = explicit_gateway_url || (stored_gateway_configured && !explicit_direct_cli);

    let cli_roles = parse_role_entries(&options.role_models)?;
    let stored_roles = parse_role_entries(&options.stored_role_models)?;

    if options.offline {
        let selected_model = raw_model.map(ModelId::gateway).transpose()?;
        let mut gw_roles = BTreeMap::new();
        for (role, raw) in &stored_roles {
            if let Ok(id) = ModelId::gateway(raw) {
                gw_roles.insert(*role, id);
            }
        }
        for (role, raw) in cli_roles {
            gw_roles.insert(role, ModelId::gateway(raw)?);
        }
        return Ok(BrokerResolution {
            broker: Arc::new(OfflineBroker) as Arc<dyn InferenceBroker>,
            selected_model,
            role_models: gw_roles,
            gateway_url: None,
        });
    }

    if !force_gateway
        && let Some(direct_res) = resolve_direct_composite(
            raw_model.as_deref(),
            &cli_roles,
            &stored_roles,
            options,
            search_rps,
            web_search_cell,
            redactor,
            runtime,
        )?
    {
        return Ok(direct_res);
    }

    let selected_model = raw_model.map(ModelId::gateway).transpose()?;
    let mut gw_roles = BTreeMap::new();
    for (role, raw) in stored_roles {
        if (force_gateway || !is_direct_slug(&raw, options))
            && let Ok(id) = ModelId::gateway(raw)
        {
            gw_roles.insert(role, id);
        }
    }
    for (role, raw) in cli_roles {
        gw_roles.insert(role, ModelId::gateway(raw)?);
    }
    let effective_gw_url = options
        .gateway_url
        .as_deref()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            options
                .stored_gateway_url
                .as_deref()
                .filter(|v| !v.is_empty())
        });
    let gateway = resolve_gateway(effective_gw_url, options.gateway_key.as_deref()).await?;
    if let Some(key) = gateway.key() {
        redactor.add_secret(key.expose_secret());
    }
    let search_resource = apply_max_rps(
        WebSearchResource::gateway(gateway.endpoint(), gateway.key().cloned()),
        search_rps,
    )?;
    let _ = web_search_cell.set(search_resource);
    let url = gateway.endpoint().url().to_owned();
    let client = gateway
        .client()
        .with_request_limits(MODEL_RECEIVE_TIMEOUT, MODEL_MAX_RESPONSE_BYTES);
    Ok(BrokerResolution {
        broker: Arc::new(ConfiguredGatewayBroker(client)),
        selected_model,
        role_models: gw_roles,
        gateway_url: Some(url),
    })
}

fn parse_role_entries(
    raw_roles: &BTreeMap<String, String>,
) -> Result<Vec<(ModelRole, String)>, Error> {
    let mut out = Vec::with_capacity(raw_roles.len());
    for (role_str, target) in raw_roles {
        let trimmed_target = target.trim();
        if trimmed_target.is_empty() {
            continue;
        }
        let Some(role) = ModelRole::ALL
            .into_iter()
            .find(|r| r.as_str().eq_ignore_ascii_case(role_str.trim()))
        else {
            let err = Error::setup(
                "provider_config",
                format!(
                    "unknown model role `{role_str}` (expected default, strong, small, fast, or creative)"
                ),
            )
            .with_prose(ErrorCode::InvalidValue.prose());
            return Err(with_fact(err, ErrorFact::Reason, "provider_config"));
        };
        out.push((role, trimmed_target.to_owned()));
    }
    Ok(out)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal broker resolution threads explicit/stored roles, runtime pool, and search resources"
)]
fn resolve_direct_composite(
    raw_model: Option<&str>,
    cli_roles: &[(ModelRole, String)],
    stored_roles: &[(ModelRole, String)],
    options: &ModelOptions,
    search_rps: Option<f64>,
    web_search_cell: &OnceLock<WebSearchResource>,
    redactor: &mut Redactor,
    runtime: Option<&SharedRuntime>,
) -> Result<Option<BrokerResolution>, Error> {
    let primary_is_direct = raw_model.is_some_and(|s| is_direct_slug(s, options));
    let cli_role_is_direct = cli_roles.iter().any(|(_, s)| is_direct_slug(s, options));
    let stored_role_is_direct = stored_roles.iter().any(|(_, s)| is_direct_slug(s, options));
    if !primary_is_direct && !cli_role_is_direct && !stored_role_is_direct {
        return Ok(None);
    }

    let mut local_leaders: BTreeMap<(String, [u8; 32]), DirectClient> = BTreeMap::new();
    let mut by_model: BTreeMap<ModelId, DirectEntry> = BTreeMap::new();
    let mut by_server: BTreeMap<String, ModelId> = BTreeMap::new();
    let mut first_url: Option<String> = None;

    let mut register_slug = |slug: &str| -> Result<ModelId, Error> {
        let mut built = build_single_direct_client(slug, options, redactor)?;
        if let Some(shared) = runtime {
            built.client = shared.attach_pacer(built.pacer_key, built.client);
        } else if let Some(leader) = local_leaders.get(&built.pacer_key) {
            built.client = built.client.share_pacer_from(leader);
        } else {
            local_leaders.insert(built.pacer_key, built.client.clone());
        }
        if first_url.is_none() {
            first_url = Some(built.url);
        }
        let id = built.client.model_id().clone();
        by_server
            .entry(id.server().to_owned())
            .or_insert_with(|| id.clone());
        by_model.entry(id.clone()).or_insert_with(|| DirectEntry {
            broker: DirectBroker::new(built.client),
            key_env: built.key_env,
            slug: slug.to_owned(),
        });
        Ok(id)
    };

    let selected_model = match raw_model {
        Some(slug) => Some(register_slug(slug)?),
        None => None,
    };

    let mut role_models = BTreeMap::new();
    let mut stored_fallback_err: Option<Error> = None;
    for (role, slug) in stored_roles {
        if cli_roles.iter().any(|(r, _)| r == role) || !is_direct_slug(slug, options) {
            continue;
        }
        match register_slug(slug) {
            Ok(id) => {
                role_models.insert(*role, id);
            }
            Err(err) => {
                if stored_fallback_err.is_none() {
                    stored_fallback_err = Some(err);
                }
            }
        }
    }
    for (role, slug) in cli_roles {
        let id = register_slug(slug)?;
        role_models.insert(*role, id);
    }

    if selected_model.is_none() && role_models.is_empty() {
        if let Some(err) = stored_fallback_err {
            return Err(err);
        }
        return Ok(None);
    }

    if let Some(resource) =
        resolve_brave_web_search(options.brave_key.as_deref(), search_rps, redactor)?
    {
        let final_resource = match runtime.and_then(SharedRuntime::direct_web_search_proxy) {
            Some((proxy_url, proxy_token)) => {
                redactor.add_secret(proxy_token.expose_secret());
                WebSearchResource::gateway_url(proxy_url, Some(proxy_token.clone()))
                    .map_err(|err| with_fact(err, ErrorFact::Reason, "plugin_resources"))?
            }
            None => resource,
        };
        let _ = web_search_cell.set(final_resource);
    }

    Ok(Some(BrokerResolution {
        broker: Arc::new(CompositeDirectBroker {
            by_model,
            by_server,
        }),
        selected_model,
        role_models,
        gateway_url: first_url,
    }))
}

fn is_direct_slug(slug: &str, options: &ModelOptions) -> bool {
    if harness_client::resolve_model_slug(slug).is_some() {
        return true;
    }
    let Some((prefix, rest)) = slug.trim().split_once('/') else {
        return false;
    };
    if rest.trim().is_empty() {
        return false;
    }
    let canonical = match prefix.trim().to_ascii_lowercase().as_str() {
        "unsloth-studio" | "unsloth-desktop" => String::from("unsloth"),
        other => other.to_owned(),
    };
    options
        .extra_providers
        .iter()
        .any(|p| p.id.eq_ignore_ascii_case(&canonical))
}

struct BuiltDirectClient {
    client: DirectClient,
    url: String,
    key_env: String,
    pacer_key: (String, [u8; 32]),
}

fn build_single_direct_client(
    slug: &str,
    options: &ModelOptions,
    redactor: &mut Redactor,
) -> Result<BuiltDirectClient, Error> {
    if let Some((spec, upstream)) = harness_client::resolve_model_slug(slug) {
        let (client, url, key_hash) = resolve_direct_provider(
            spec,
            upstream,
            slug,
            &options.provider_keys,
            &options.provider_urls,
            redactor,
        )?;
        let scope = pacer_host_scope(&url, spec.name);
        return Ok(BuiltDirectClient {
            client,
            url,
            key_env: spec.key_env.to_owned(),
            pacer_key: (scope, key_hash),
        });
    }

    let Some((prefix, rest)) = slug.trim().split_once('/') else {
        let err = Error::setup(
            "provider_config",
            format!("expected `<provider>/<model>` direct model slug, got `{slug}`"),
        )
        .with_prose(ErrorCode::InvalidValue.prose());
        return Err(with_fact(err, ErrorFact::Reason, "provider_config"));
    };
    let upstream_raw = rest.trim();
    let canonical = match prefix.trim().to_ascii_lowercase().as_str() {
        "unsloth-studio" | "unsloth-desktop" => String::from("unsloth"),
        other => other.to_owned(),
    };
    let Some(extra) = options
        .extra_providers
        .iter()
        .find(|item| item.id.eq_ignore_ascii_case(&canonical))
    else {
        let err = Error::setup(
            "provider_config",
            format!("unknown direct provider `{prefix}` in `{slug}`"),
        )
        .with_prose(ErrorCode::InvalidValue.prose());
        return Err(with_fact(err, ErrorFact::Reason, "provider_config"));
    };

    let raw_key = non_empty_env(&extra.key_env).or_else(|| {
        options
            .provider_keys
            .get(&extra.key_env)
            .filter(|val| !val.is_empty())
            .cloned()
    });
    let Some(raw_key) = raw_key else {
        let err = Error::setup(
            "provider_auth",
            format!(
                "direct provider model `{slug}` requires `{}` in the environment or credential store",
                extra.key_env
            ),
        )
        .with_prose("The model backend credentials are not configured.");
        let err = with_fact(err, ErrorFact::Name, extra.key_env.as_str());
        return Err(with_fact(err, ErrorFact::Path, slug));
    };
    let key_hash: [u8; 32] = Sha256::digest(raw_key.as_bytes()).into();
    let secret = SecretString::new(raw_key).map_err(|err| {
        let err = with_fact(err, ErrorFact::Name, extra.key_env.as_str());
        with_fact(err, ErrorFact::Reason, "provider_empty_key")
    })?;
    redactor.add_secret(secret.expose_secret());

    let (base_url, upstream_model) = resolve_extra_url_and_model(extra, upstream_raw, slug)?;
    let dialect = match extra.dialect.as_str() {
        "anthropic" => Dialect::Anthropic,
        "gemini" => Dialect::Gemini,
        _ => Dialect::OpenAi,
    };
    let client = DirectClient::with_endpoint(&extra.id, dialect, &base_url, upstream_model, secret)
        .map(|c| c.with_request_limits(MODEL_RECEIVE_TIMEOUT, MODEL_MAX_RESPONSE_BYTES))
        .map_err(|err| with_fact(err, ErrorFact::Reason, "provider_config"))?;
    let scope = pacer_host_scope(&base_url, &extra.id);
    Ok(BuiltDirectClient {
        client,
        url: base_url,
        key_env: extra.key_env.clone(),
        pacer_key: (scope, key_hash),
    })
}

fn pacer_host_scope(base_url: &str, fallback_provider: &str) -> String {
    let Ok(parsed) = Url::parse(base_url) else {
        return fallback_provider.to_owned();
    };
    let Some(host) = parsed.host_str() else {
        return fallback_provider.to_owned();
    };
    let lower = host.to_ascii_lowercase();
    if lower.ends_with(".api.runpod.ai") {
        return String::from("api.runpod.ai");
    }
    match parsed.port() {
        Some(port) => format!("{lower}:{port}"),
        None => lower,
    }
}

pub(super) fn resolve_direct_provider(
    spec: &'static ProviderSpec,
    upstream: &str,
    slug: &str,
    provider_keys: &BTreeMap<String, String>,
    provider_urls: &BTreeMap<String, String>,
    redactor: &mut Redactor,
) -> Result<(DirectClient, String, [u8; 32]), Error> {
    let raw_key = non_empty_env(spec.key_env).or_else(|| {
        provider_keys
            .get(spec.key_env)
            .filter(|val| !val.is_empty())
            .cloned()
    });
    let Some(raw_key) = raw_key else {
        let err = Error::setup(
            "provider_auth",
            format!(
                "direct provider model `{slug}` requires `{}` in the environment or credential store",
                spec.key_env
            ),
        )
        .with_prose("The model backend credentials are not configured.");
        let err = with_fact(err, ErrorFact::Name, spec.key_env);
        return Err(with_fact(err, ErrorFact::Path, slug));
    };
    let key_hash: [u8; 32] = Sha256::digest(raw_key.as_bytes()).into();
    let secret = SecretString::new(raw_key).map_err(|err| {
        let err = with_fact(err, ErrorFact::Name, spec.key_env);
        with_fact(err, ErrorFact::Reason, "provider_empty_key")
    })?;
    redactor.add_secret(secret.expose_secret());
    let base_url = provider_urls
        .get(spec.name)
        .filter(|val| !val.is_empty())
        .map_or(spec.base_url, String::as_str);
    let client = DirectClient::with_endpoint(spec.name, spec.dialect, base_url, upstream, secret)
        .map(|client| client.with_request_limits(MODEL_RECEIVE_TIMEOUT, MODEL_MAX_RESPONSE_BYTES))
        .map_err(|err| with_fact(err, ErrorFact::Reason, "provider_config"))?;
    Ok((client, base_url.to_owned(), key_hash))
}

fn resolve_extra_url_and_model<'a>(
    extra: &CustomProviderSpec,
    upstream_raw: &'a str,
    slug: &str,
) -> Result<(String, &'a str), Error> {
    if extra.id == "runpod" && extra.base_url == "https://api.runpod.ai/v2" {
        let Some((endpoint_id, model_name)) = upstream_raw.split_once('/') else {
            let err = Error::setup(
                "provider_config",
                format!(
                    "`{slug}` requires either a configured RunPod Base URL (in `runvil login` or `RUNPOD_BASE_URL`) or `runpod/<ENDPOINT_ID>/<MODEL>`"
                ),
            )
            .with_prose("The model backend endpoint URL is incomplete.");
            return Err(with_fact(err, ErrorFact::Reason, "provider_config"));
        };
        let ep = endpoint_id.trim();
        let mdl = model_name.trim();
        if ep.is_empty() || mdl.is_empty() {
            let err = Error::setup(
                "provider_config",
                format!(
                    "invalid RunPod model slug `{slug}` (expected `runpod/<ENDPOINT_ID>/<MODEL>`)"
                ),
            )
            .with_prose("The model backend endpoint URL is incomplete.");
            return Err(with_fact(err, ErrorFact::Reason, "provider_config"));
        }
        return Ok((format!("https://api.runpod.ai/v2/{ep}/openai/v1"), mdl));
    }
    Ok((extra.base_url.clone(), upstream_raw))
}

pub(super) fn resolve_search_rps(cli_rps: Option<f64>) -> Result<Option<f64>, Error> {
    resolve_search_rps_with(cli_rps, non_empty_env)
}

pub(super) fn resolve_search_rps_with(
    cli_rps: Option<f64>,
    read_env: impl Fn(&str) -> Option<String>,
) -> Result<Option<f64>, Error> {
    if let Some(rps) = cli_rps {
        RateLimit::per_second(rps).map_err(|mut err| {
            err.message =
                format!("invalid --search-rps value: {rps:?} (must be a positive finite number)");
            with_fact(err, ErrorFact::Reason, "cli_search_rps")
        })?;
        return Ok(Some(rps));
    }
    let Some(raw) = read_env("RUNVIL_SEARCH_RPS") else {
        return Ok(None);
    };
    let Ok(rps) = raw.parse::<f64>() else {
        return Err(env_rps_error(format!(
            "invalid RUNVIL_SEARCH_RPS value: {raw:?} (must be a positive finite number)"
        )));
    };
    if !rps.is_finite() {
        return Err(env_rps_error(format!(
            "invalid RUNVIL_SEARCH_RPS value: {raw:?} (must be a positive finite number)"
        )));
    }
    if rps <= 0.0 {
        return Err(env_rps_error(format!(
            "RUNVIL_SEARCH_RPS must be greater than 0, got {raw:?}"
        )));
    }
    RateLimit::per_second(rps).map_err(|mut err| {
        err.message = format!("RUNVIL_SEARCH_RPS value out of range: {raw:?}");
        with_fact(err, ErrorFact::Reason, "env_search_rps")
    })?;
    Ok(Some(rps))
}

fn env_rps_error(message: String) -> Error {
    Error::setup("env_search_rps", message).with_prose(ErrorCode::InvalidValue.prose())
}

pub(super) fn resolve_brave_web_search(
    cli_brave_key: Option<&str>,
    search_rps: Option<f64>,
    redactor: &mut Redactor,
) -> Result<Option<WebSearchResource>, Error> {
    resolve_brave_web_search_with(cli_brave_key, search_rps, redactor, non_empty_env)
}

pub(super) fn resolve_brave_web_search_with(
    cli_brave_key: Option<&str>,
    search_rps: Option<f64>,
    redactor: &mut Redactor,
    read_env: impl Fn(&str) -> Option<String>,
) -> Result<Option<WebSearchResource>, Error> {
    let raw_key = match cli_brave_key {
        Some(key) => Some(key.to_owned()),
        None => read_env("BRAVE_API_KEY"),
    };
    let Some(raw_key) = raw_key else {
        return Ok(None);
    };
    let secret = SecretString::new(raw_key)
        .map_err(|err| with_fact(err, ErrorFact::Reason, "brave_auth"))?;
    redactor.add_secret(secret.expose_secret());
    let mut resource = WebSearchResource::brave(secret);
    if let Some(base_url) = read_env("BRAVE_SEARCH_BASE_URL") {
        resource = resource.with_base_url(&base_url).map_err(|mut err| {
            err.message = format!("invalid BRAVE_SEARCH_BASE_URL: {}", err.message);
            let err = with_fact(err, ErrorFact::Name, DEFAULT_BRAVE_BASE_URL);
            with_fact(err, ErrorFact::Reason, "brave_base_url")
        })?;
    }
    apply_max_rps(resource, search_rps).map(Some)
}

fn apply_max_rps(
    resource: WebSearchResource,
    search_rps: Option<f64>,
) -> Result<WebSearchResource, Error> {
    let Some(rps) = search_rps else {
        return Ok(resource);
    };
    resource
        .with_max_rps(rps)
        .map_err(|err| with_fact(err, ErrorFact::Reason, "cli_search_rps"))
}

async fn resolve_gateway(cli_url: Option<&str>, cli_key: Option<&str>) -> Result<Gateway, Error> {
    let url = cli_url
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| non_empty_env("RUNVIL_GATEWAY_URL"));
    let explicit_cli_key = cli_key.is_some();
    let key = cli_key
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| non_empty_env("RUNVIL_GATEWAY_API_KEY"));

    if let Some(url) = url {
        let endpoint = GatewayEndpoint::new(&url)
            .map_err(|err| with_fact(err, ErrorFact::Reason, "gateway_url"))?;
        return match key {
            Some(raw_key) => {
                let secret = SecretString::new(raw_key)
                    .map_err(|err| with_fact(err, ErrorFact::Reason, "gateway_empty_key"))?;
                Ok(Gateway::new(endpoint).with_key(secret))
            }
            None if endpoint.is_loopback() => Ok(Gateway::new(endpoint)),
            None => Err(Error::setup(
                "gateway_missing_key",
                "non-loopback Gateway URL requires an API key, but neither `--gateway-key` nor `RUNVIL_GATEWAY_API_KEY` is set",
            )
            .with_prose("The model backend requires credentials for non-local connections.")),
        };
    }

    if explicit_cli_key {
        return Err(Error::setup(
            "gateway_key_without_url",
            "`--gateway-key` is set, but neither `--gateway-url` nor `RUNVIL_GATEWAY_URL` is set",
        )
        .with_prose("A gateway key was supplied without a gateway URL."));
    }

    let join_res = tokio::task::spawn_blocking(Gateway::find).await;
    match join_res {
        Ok(Ok(gateway)) => Ok(gateway),
        Ok(Err(err)) => Err(with_fact(err, ErrorFact::Reason, "gateway_discovery_file")),
        Err(join_err) => {
            let err = Error::specific(
                ErrorCode::Unavailable,
                format!("gateway discovery task failed: {join_err}"),
            );
            Err(with_fact(err, ErrorFact::Reason, "gateway_discovery_task"))
        }
    }
}

pub(super) fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}
