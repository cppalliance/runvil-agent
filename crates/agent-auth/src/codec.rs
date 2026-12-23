//! Versioned `[major, minor]` preset-dictionary raw-DEFLATE codec (`flate2`)
//! for packing Runvil role bindings, Base URL overrides, and custom endpoints
//! into a binary OS keyring blob (`Entry::set_secret`).

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

use crate::endpoints::StoredConfig;
use crate::error::AuthError;

pub(crate) const DICT_MAJOR: u8 = 1;

pub(crate) const DICT_MINOR: u8 = 0;

/// Windows Credential Manager's `CRED_MAX_CREDENTIAL_BLOB_SIZE` per entry.
pub(crate) const WINCRED_BLOB_CAP: usize = 2560;

/// Hard decompression cap (`256 KiB`) preventing malformed keyring blobs from
/// exhausting process memory.
const MAX_DECOMPRESSED_BYTES: usize = 256 * 1024;

/// Static preset LZ77/DEFLATE dictionary (`v1.0`) pre-populated with Runvil's
/// exact JSON keys, punctuation, role names, dialects, URL prefixes, and model
/// slug stems. Never stored in the keyring blob.
const DICT_V1_0: &[u8] = br#"{"urls":{},"custom":[{"id":"","display_name":"","base_url":"https://","dialect":"openai"},{"dialect":"anthropic"},{"dialect":"gemini"}],"roles":{"default":"","strong":"","small":"","fast":"","creative":""}}"http://127.0.0.1:8888/v1""http://127.0.0.1:8189/v1""https://api.runpod.ai/v2/""/openai/v1""https://api.anthropic.com/v1""https://api.openai.com/v1""https://generativelanguage.googleapis.com/v1beta""https://openrouter.ai/api/v1""https://api.x.ai/v1""https://api.deepseek.com/v1""https://api.groq.com/openai/v1""https://api.mistral.ai/v1""https://dashscope-intl.aliyuncs.com/compatible-mode/v1""https://api.moonshot.ai/v1""anthropic/claude-opus-4-6""anthropic/claude-sonnet-4-6""anthropic/claude-haiku-4-5""openai/gpt-5""openai/o3""gemini/gemini-2.5-pro""gemini/gemini-2.5-flash""openrouter/anthropic/""openrouter/google/""openrouter/deepseek/""unsloth/""runpod/""groq/""deepseek/deepseek-""xai/grok-""qwen/qwen""moonshot/kimi-""#;

/// Encodes `config` into `[DICT_MAJOR, DICT_MINOR] || raw_deflate(json)`.
pub(crate) fn encode_config(config: &StoredConfig) -> Result<Vec<u8>, AuthError> {
    let raw_json = serde_json::to_vec(config)
        .map_err(|err| AuthError::Encrypt(format!("failed to serialize config JSON: {err}")))?;

    let mut compressor = Compress::new(Compression::best(), false);
    compressor
        .set_dictionary(DICT_V1_0)
        .map_err(|err| AuthError::Encrypt(format!("failed to set DEFLATE dictionary: {err}")))?;

    let mut out = Vec::with_capacity(raw_json.len().min(512) + 16);
    out.push(DICT_MAJOR);
    out.push(DICT_MINOR);

    let mut chunk = [0_u8; 1024];
    let mut consumed = 0usize;
    loop {
        let before_in = compressor.total_in();
        let before_out = compressor.total_out();
        let flush = if consumed >= raw_json.len() {
            FlushCompress::Finish
        } else {
            FlushCompress::None
        };
        let status = compressor
            .compress(&raw_json[consumed..], &mut chunk, flush)
            .map_err(|err| AuthError::Encrypt(format!("DEFLATE compression failed: {err}")))?;
        let read = usize::try_from(compressor.total_in() - before_in).unwrap_or(0);
        let written = usize::try_from(compressor.total_out() - before_out).unwrap_or(0);
        consumed += read;
        out.extend_from_slice(&chunk[..written]);
        if status == Status::StreamEnd {
            break;
        }
    }
    Ok(out)
}

/// Decodes a `[major, minor] || raw_deflate(json)` keyring blob back into
/// [`StoredConfig`].
pub(crate) fn decode_config(blob: &[u8]) -> Result<StoredConfig, AuthError> {
    let &[major, minor, ref payload @ ..] = blob else {
        return Err(AuthError::VaultDamaged(String::from(
            "compressed keyring config is shorter than its 2-byte version header",
        )));
    };
    let dict = select_dictionary(major, minor)?;

    let mut decompressor = Decompress::new(false);
    decompressor
        .set_dictionary(dict)
        .map_err(|err| AuthError::VaultDamaged(format!("DEFLATE dictionary init failed: {err}")))?;

    let mut json_bytes = Vec::with_capacity(512);
    let mut chunk = [0_u8; 2048];
    let mut offset = 0usize;
    loop {
        let before_in = decompressor.total_in();
        let before_out = decompressor.total_out();
        let flush = if offset >= payload.len() {
            FlushDecompress::Finish
        } else {
            FlushDecompress::None
        };
        let status = decompressor
            .decompress(&payload[offset..], &mut chunk, flush)
            .map_err(|err| {
                AuthError::VaultDamaged(format!("corrupt compressed keyring config: {err}"))
            })?;
        let read = usize::try_from(decompressor.total_in() - before_in).unwrap_or(0);
        let written = usize::try_from(decompressor.total_out() - before_out).unwrap_or(0);
        offset += read;
        if json_bytes.len() + written > MAX_DECOMPRESSED_BYTES {
            return Err(AuthError::VaultDamaged(String::from(
                "compressed keyring config exceeded 256 KiB safety ceiling",
            )));
        }
        json_bytes.extend_from_slice(&chunk[..written]);
        if status == Status::StreamEnd {
            break;
        }
        if read == 0 && written == 0 {
            return Err(AuthError::VaultDamaged(String::from(
                "truncated compressed keyring config stream",
            )));
        }
    }

    serde_json::from_slice(&json_bytes)
        .map_err(|err| AuthError::VaultDamaged(format!("invalid keyring config JSON: {err}")))
}

fn select_dictionary(major: u8, minor: u8) -> Result<&'static [u8], AuthError> {
    match (major, minor) {
        (1, 0) => Ok(DICT_V1_0),
        _ => Err(AuthError::VaultDamaged(format!(
            "unsupported keyring config dictionary version {major}.{minor} (this binary supports {DICT_MAJOR}.{DICT_MINOR})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{DICT_MAJOR, DICT_MINOR, WINCRED_BLOB_CAP, decode_config, encode_config};
    use crate::endpoints::{CustomDialect, CustomEndpoint, StoredConfig};
    use crate::error::AuthError;

    #[test]
    fn preset_dictionary_packs_roles_and_many_endpoints_far_below_wincred_limit() {
        let mut roles = BTreeMap::new();
        roles.insert(
            String::from("default"),
            String::from("anthropic/claude-sonnet-4-6"),
        );
        roles.insert(
            String::from("strong"),
            String::from("anthropic/claude-opus-4-6"),
        );
        roles.insert(
            String::from("fast"),
            String::from("gemini/gemini-2.5-flash"),
        );
        roles.insert(
            String::from("small"),
            String::from("unsloth/Qwen3-32B-GGUF"),
        );
        roles.insert(
            String::from("creative"),
            String::from("openrouter/anthropic/claude-opus-4-6"),
        );

        let mut custom = Vec::new();
        for idx in 0..15 {
            custom.push(CustomEndpoint {
                id: format!("runpod-worker-{idx}"),
                display_name: format!("RunPod vLLM Worker {idx}"),
                base_url: format!("https://api.runpod.ai/v2/ep_worker_{idx}/openai/v1"),
                dialect: CustomDialect::Openai,
            });
        }
        let mut urls = BTreeMap::new();
        urls.insert(
            String::from("unsloth"),
            String::from("http://127.0.0.1:8888/v1"),
        );

        let cfg = StoredConfig {
            urls,
            custom,
            roles,
        };
        let raw_json = serde_json::to_vec(&cfg).expect("json");
        let compressed = encode_config(&cfg).expect("encode");

        assert_eq!(compressed[0], DICT_MAJOR);
        assert_eq!(compressed[1], DICT_MINOR);
        assert!(
            compressed.len() < raw_json.len() / 2,
            "expected >2x compression, got {} bytes from {} bytes JSON",
            compressed.len(),
            raw_json.len()
        );
        assert!(
            compressed.len() < WINCRED_BLOB_CAP,
            "15 custom endpoints + 5 roles fit in one 2560B WinCred slot (got {} bytes)",
            compressed.len()
        );

        let round_trip = decode_config(&compressed).expect("decode");
        assert_eq!(round_trip, cfg);

        let mut unknown_ver = compressed;
        unknown_ver[0] = 99;
        let err = decode_config(&unknown_ver).expect_err("unknown major rejected");
        assert!(matches!(err, AuthError::VaultDamaged(_)));
    }
}
