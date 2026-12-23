//! Model, Gateway, direct-provider, and Brave Search broker resolution.

use std::collections::BTreeMap;
use std::env;
use std::num::NonZeroU64;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use harness_client::{
    DEFAULT_BRAVE_BASE_URL, Dialect, DirectBroker, DirectClient, ProviderSpec, RateLimit,
    WebSearchResource,
};
use runvil::effect::Round;
use runvil::harness::{InferenceBroker, OfflineBroker, PieceSink};
use runvil::model::{Completion, CompletionOptions, Message, ModelBinding, ModelCatalog, ModelId};
use runvil::{BoxFuture, Error, ErrorCode, ErrorFact, ToolInfo};
use runvil_client::{Gateway, GatewayClient, GatewayEndpoint, SecretString, with_fact};

use crate::redact::Redactor;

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

/// Model routing and web-search configuration supplied by the caller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelOptions {
    /// Run with [`OfflineBroker`] (zero model calls).
    pub offline: bool,
    /// Explicit `--model` override (`<provider>/<model>` or gateway model id).
    pub model: Option<String>,
    /// Explicit `--gateway-url` override.
    pub gateway_url: Option<String>,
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
struct AttributedDirectBroker {
    inner: DirectBroker,
    key_env: String,
    slug: String,
}

impl AttributedDirectBroker {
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
}

impl InferenceBroker for AttributedDirectBroker {
    fn models(&self) -> BoxFuture<'static, Result<ModelCatalog, Error>> {
        let fut = self.inner.models();
        let key_env = self.key_env.clone();
        let slug = self.slug.clone();
        Box::pin(async move {
            fut.await
                .map_err(|err| Self::tag_error(err, &key_env, &slug))
        })
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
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
        let fut = self
            .inner
            .chat(binding, messages, tools, options, round, on_piece);
        let key_env = self.key_env.clone();
        let slug = self.slug.clone();
        Box::pin(async move {
            fut.await
                .map_err(|err| Self::tag_error(err, &key_env, &slug))
        })
    }
}

pub(super) struct BrokerResolution {
    pub(super) broker: Arc<dyn InferenceBroker>,
    pub(super) selected_model: Option<ModelId>,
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
) -> Result<BrokerResolution, Error> {
    let explicit_gateway_url = options
        .gateway_url
        .as_deref()
        .is_some_and(|value| !value.is_empty())
        || non_empty_env("RUNVIL_GATEWAY_URL").is_some();

    if options.offline {
        let selected_model = raw_model.map(ModelId::gateway).transpose()?;
        return Ok(BrokerResolution {
            broker: Arc::new(OfflineBroker) as Arc<dyn InferenceBroker>,
            selected_model,
            gateway_url: None,
        });
    }

    if !explicit_gateway_url && let Some(slug) = raw_model.as_deref() {
        if let Some((spec, upstream)) = harness_client::resolve_model_slug(slug) {
            let (client, resolved_url) = resolve_direct_provider(
                spec,
                upstream,
                slug,
                &options.provider_keys,
                &options.provider_urls,
                redactor,
            )?;
            if let Some(resource) =
                resolve_brave_web_search(options.brave_key.as_deref(), search_rps, redactor)?
            {
                let _ = web_search_cell.set(resource);
            }
            let model_id = client.model_id().clone();
            return Ok(BrokerResolution {
                broker: Arc::new(AttributedDirectBroker {
                    inner: DirectBroker::new(client),
                    key_env: spec.key_env.to_owned(),
                    slug: slug.to_owned(),
                }),
                selected_model: Some(model_id),
                gateway_url: Some(resolved_url),
            });
        }

        if let Some(extra_res) =
            resolve_extra_direct_provider(slug, options, search_rps, web_search_cell, redactor)?
        {
            return Ok(extra_res);
        }
    }

    let selected_model = raw_model.map(ModelId::gateway).transpose()?;
    let gateway = resolve_gateway(
        options.gateway_url.as_deref(),
        options.gateway_key.as_deref(),
    )
    .await?;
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
        gateway_url: Some(url),
    })
}

pub(super) fn resolve_direct_provider(
    spec: &'static ProviderSpec,
    upstream: &str,
    slug: &str,
    provider_keys: &BTreeMap<String, String>,
    provider_urls: &BTreeMap<String, String>,
    redactor: &mut Redactor,
) -> Result<(DirectClient, String), Error> {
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
    Ok((client, base_url.to_owned()))
}

fn resolve_extra_direct_provider(
    slug: &str,
    options: &ModelOptions,
    search_rps: Option<f64>,
    web_search_cell: &OnceLock<WebSearchResource>,
    redactor: &mut Redactor,
) -> Result<Option<BrokerResolution>, Error> {
    let Some((prefix, rest)) = slug.trim().split_once('/') else {
        return Ok(None);
    };
    let upstream_raw = rest.trim();
    if upstream_raw.is_empty() {
        return Ok(None);
    }
    let canonical_prefix = match prefix.trim().to_ascii_lowercase().as_str() {
        "unsloth-studio" | "unsloth-desktop" => "unsloth",
        other => {
            return resolve_matched_extra(
                other,
                upstream_raw,
                slug,
                options,
                search_rps,
                web_search_cell,
                redactor,
            );
        }
    };
    resolve_matched_extra(
        canonical_prefix,
        upstream_raw,
        slug,
        options,
        search_rps,
        web_search_cell,
        redactor,
    )
}

fn resolve_matched_extra(
    provider_id: &str,
    upstream_raw: &str,
    slug: &str,
    options: &ModelOptions,
    search_rps: Option<f64>,
    web_search_cell: &OnceLock<WebSearchResource>,
    redactor: &mut Redactor,
) -> Result<Option<BrokerResolution>, Error> {
    let Some(extra) = options
        .extra_providers
        .iter()
        .find(|item| item.id.eq_ignore_ascii_case(provider_id))
    else {
        return Ok(None);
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

    if let Some(resource) =
        resolve_brave_web_search(options.brave_key.as_deref(), search_rps, redactor)?
    {
        let _ = web_search_cell.set(resource);
    }
    let model_id = client.model_id().clone();
    Ok(Some(BrokerResolution {
        broker: Arc::new(AttributedDirectBroker {
            inner: DirectBroker::new(client),
            key_env: extra.key_env.clone(),
            slug: slug.to_owned(),
        }),
        selected_model: Some(model_id),
        gateway_url: Some(base_url),
    }))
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
