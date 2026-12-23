//! Shared loopback Brave Search multiplexer (`POST /internal/web_search`).
//!
//! Caches one [`runvil_client::WebSearchClient`] per
//! `(base_url, sha256(api_key), rps_bits)` while resolving credentials fresh
//! from the environment and [`agent_auth::CredentialStore`] so concurrent
//! prompt runs share one global Brave RPS queue and 429 cooldown without
//! restarting the daemon after key rotation.

use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use agent_auth::{CredentialStore, find_provider};
use runvil_client::{
    DEFAULT_BRAVE_BASE_URL, RateLimit, SearchRequest, SearchResults, SecretString, WebSearchClient,
    WebSearchResource,
};
use sha2::{Digest as _, Sha256};

const MAX_SEARCH_CLIENTS: usize = 16;

type CacheKey = (String, [u8; 32], u64);

#[derive(Default)]
struct SearchPool {
    clients: BTreeMap<CacheKey, WebSearchClient>,
    order: VecDeque<CacheKey>,
}

impl SearchPool {
    fn get_or_insert(&mut self, key: CacheKey) -> WebSearchClient {
        if let Some(existing) = self.clients.get(&key) {
            return existing.clone();
        }
        if self.clients.len() >= MAX_SEARCH_CLIENTS
            && let Some(oldest) = self.order.pop_front()
        {
            self.clients.remove(&oldest);
        }
        let client = WebSearchClient::new();
        self.order.push_back(key.clone());
        self.clients.insert(key, client.clone());
        client
    }
}

/// Process-wide shared Brave Search proxy serving `/internal/web_search`.
pub(crate) struct SearchProxy {
    default_rps: Option<f64>,
    no_keyring: bool,
    credentials_dir: Option<PathBuf>,
    pool: Mutex<SearchPool>,
}

impl std::fmt::Debug for SearchProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchProxy")
            .field("default_rps", &self.default_rps)
            .field("no_keyring", &self.no_keyring)
            .finish_non_exhaustive()
    }
}

impl SearchProxy {
    pub(crate) fn new(
        default_rps: Option<f64>,
        no_keyring: bool,
        credentials_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            default_rps,
            no_keyring,
            credentials_dir,
            pool: Mutex::new(SearchPool::default()),
        }
    }

    pub(crate) async fn execute(
        &self,
        request: &SearchRequest,
    ) -> Result<SearchResults, (u16, String)> {
        let (secret_raw, base_url) = self.resolve_brave_credentials()?;
        let rps = self.resolve_effective_rps()?;
        let key_hash: [u8; 32] = Sha256::digest(secret_raw.as_bytes()).into();
        let rps_bits = rps.map_or(0, f64::to_bits);

        let secret = SecretString::new(secret_raw)
            .map_err(|err| (400, format!("invalid Brave key: {}", err.message)))?;
        let mut resource = WebSearchResource::brave(secret);
        if base_url != DEFAULT_BRAVE_BASE_URL {
            resource = resource
                .with_base_url(&base_url)
                .map_err(|err| (400, format!("invalid Brave base URL: {}", err.message)))?;
        }
        if let Some(rps_val) = rps {
            resource = resource
                .with_max_rps(rps_val)
                .map_err(|err| (400, format!("invalid Brave RPS: {}", err.message)))?;
        }

        let client = self
            .pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert((base_url, key_hash, rps_bits));

        client.search(&resource, request).await.map_err(|err| {
            let status = match err.code {
                runvil::ErrorCode::ToolInvalidArguments | runvil::ErrorCode::InvalidValue => 400,
                runvil::ErrorCode::RateLimited => 429,
                runvil::ErrorCode::Timeout => 504,
                _ => 502,
            };
            (status, err.prose)
        })
    }

    fn resolve_brave_credentials(&self) -> Result<(String, String), (u16, String)> {
        let env_key = non_empty_env("BRAVE_API_KEY");
        let env_url = non_empty_env("BRAVE_SEARCH_BASE_URL");
        if self.no_keyring {
            let key = env_key.ok_or_else(|| {
                (
                    503,
                    String::from("web_search: BRAVE_API_KEY is not configured"),
                )
            })?;
            return Ok((
                key,
                env_url.unwrap_or_else(|| String::from(DEFAULT_BRAVE_BASE_URL)),
            ));
        }

        let store = match &self.credentials_dir {
            Some(dir) => CredentialStore::open_vault_only(dir.clone()),
            None => CredentialStore::open_default(),
        };
        let entry = find_provider("brave").map_err(|err| (500, err.to_string()))?;
        let key = match env_key {
            Some(k) => k,
            None => store
                .resolve_entry(entry)
                .map_err(|err| (500, err.to_string()))?
                .map(|(s, _)| s)
                .ok_or_else(|| {
                    (
                        503,
                        String::from("web_search: BRAVE_API_KEY is not configured"),
                    )
                })?,
        };
        let url = match env_url {
            Some(u) => u,
            None => store
                .effective_base_url(entry)
                .unwrap_or_else(|_| String::from(DEFAULT_BRAVE_BASE_URL)),
        };
        Ok((key, url))
    }

    fn resolve_effective_rps(&self) -> Result<Option<f64>, (u16, String)> {
        if let Some(rps) = self.default_rps {
            RateLimit::per_second(rps).map_err(|err| (400, err.message))?;
            return Ok(Some(rps));
        }
        let Some(raw) = non_empty_env("RUNVIL_SEARCH_RPS") else {
            return Ok(None);
        };
        let rps = raw
            .parse::<f64>()
            .map_err(|_| (400, format!("invalid RUNVIL_SEARCH_RPS `{raw}`")))?;
        RateLimit::per_second(rps).map_err(|err| (400, err.message))?;
        Ok(Some(rps))
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}
