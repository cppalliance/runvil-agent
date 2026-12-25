//! Application-owned settings for the linked RAG Plugin.
use std::collections::BTreeMap;
use std::path::PathBuf;

use runvil::PluginSet;
use runvil::harness::PluginSource;
use serde_json::{Value, json};

/// Only the application authorizes startup downloads. Per-Host policy
/// governs subsequent requests. Neither enters a prompt or journal.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Settings {
    directory: Option<PathBuf>,
    runtime: Option<PathBuf>,
    downloads: bool,
}

impl Settings {
    pub(super) fn for_process(downloads: bool) -> Self {
        let library = if cfg!(windows) {
            "onnxruntime.dll"
        } else if cfg!(target_os = "macos") {
            "libonnxruntime.dylib"
        } else {
            "libonnxruntime.so"
        };
        let directory = std::env::var_os("RUNVIL_EMBEDDINGS_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".runvil/embeddings")));
        let runtime = std::env::var_os("RUNVIL_ONNX_RUNTIME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .map(|exe| exe.with_file_name("runvil-runtime").join(library))
            });
        Self {
            directory,
            runtime,
            downloads,
        }
    }

    pub(super) fn configure_startup(
        &self,
        document: &mut serde_json::Map<String, Value>,
        startup: super::Startup,
    ) {
        if self.downloads
            && startup == super::Startup::Live
            && let Some(dir) = &self.directory
            && dir.is_absolute()
        {
            document.insert("ragPrefetch".into(), json!(dir));
        }
    }

    fn value(&self, offline: bool) -> Value {
        let policy = if self.downloads && !offline {
            "on_demand"
        } else {
            "cache_only"
        };
        let mut rag = json!({"download_policy": policy});
        if let Some(dir) = &self.directory {
            rag["embeddings_dir"] = json!(dir);
        }
        if let Some(path) = &self.runtime {
            rag["runtime_path"] = json!(path);
        }
        rag
    }

    pub(super) fn apply(&self, settings: &mut BTreeMap<String, Value>, offline: bool) {
        if let Some(rag) = settings.get_mut("rag") {
            *rag = self.value(offline);
        }
    }

    pub(super) fn for_plugin(
        &self,
        plugin: &runvil::harness::Plugin,
        offline: bool,
    ) -> Option<Value> {
        if !matches!(plugin.source(), PluginSource::Linked) || plugin.name() != "rag" {
            return None;
        }
        Some(self.value(offline))
    }
}

#[test]
fn prefetch_is_only_authorized_at_fresh_online_startup() {
    use super::Startup;
    let dir = std::env::temp_dir();
    for (startup, downloads, allowed) in [
        (Startup::Live, true, true),
        (Startup::Live, false, false),
        (Startup::Offline, false, false),
        (Startup::Continuation, true, false),
    ] {
        let settings = Settings {
            directory: Some(dir.clone()),
            runtime: None,
            downloads,
        };
        let mut document = serde_json::Map::new();
        settings.configure_startup(&mut document, startup);
        assert_eq!(
            document.get("ragPrefetch").cloned(),
            allowed.then(|| json!(dir))
        );
        assert_eq!(settings.value(true)["download_policy"], "cache_only");
    }
}

// Only the shipped linked implementation can be reconstructed. Check its whole
// catalog so a new mutable tool or sibling Pack fails closed until reviewed.
pub(super) fn restores(set: &PluginSet, slot: usize) -> bool {
    let plugin = &set.plugins()[slot];
    if !matches!(plugin.source(), PluginSource::Linked)
        || plugin.name() != "rag"
        || plugin.packs().len() != 1
        || plugin.packs()[0].fqn.as_ref() != "runvil/rag"
    {
        return false;
    }
    let Ok((tools, _)) = plugin.catalog("runvil/rag") else {
        return false;
    };
    let expected = [
        ("create", true),
        ("add", true),
        ("query", false),
        ("remove", true),
        ("clear", true),
    ];
    tools.len() == expected.len()
        && expected.iter().all(|(name, observed)| {
            tools
                .iter()
                .any(|tool| tool.name == *name && tool.observe_replay == *observed)
        })
}
