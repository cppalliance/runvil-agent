//! A replayed answer skips the Plugin's implementation. A fresh instance
//! cannot be assumed to contain the state that implementation would have built.

use std::collections::{BTreeMap, BTreeSet};

use runvil::harness::{Record, RecordKind, make_recorder_error};
use runvil_types::{Error, ErrorCode, ErrorFact, PackId, ToolId, with_fact};
use serde::Deserialize;
use serde_json::Value;

use super::ExecEnv;

#[derive(Deserialize)]
struct Binding {
    id: PackId,
    kind: String,
    plugin_slot: Option<usize>,
    available: bool,
}

/// All winning Packs of each affected Plugin, including siblings which did
/// not themselves receive a request. Slots identify instances, not names.
#[derive(Default)]
pub(super) struct Continuation {
    blocked: BTreeMap<PackId, String>,
}

impl Continuation {
    pub(super) async fn for_run(env: &ExecEnv, roster: &Value) -> Result<Self, Error> {
        let approved = &env.assets.plugins;
        let plugins = approved.set.plugins();
        if plugins.len() == approved.stateless_slots.len() {
            return Ok(Self::default());
        }

        // Core compares this roster with the current snapshot before the
        // first step. Offered Packs are not authoritative after shadowing.
        let mut owners = BTreeMap::new();
        let rag = PackId::parse("rag")?;
        for binding in Vec::<Binding>::deserialize(roster).map_err(make_recorder_error)? {
            if !binding.available || binding.kind != "plugin" {
                continue;
            }
            let slot = binding
                .plugin_slot
                .filter(|&i| i < plugins.len())
                .ok_or_else(|| make_recorder_error("invalid winning Plugin slot"))?;
            let restored = binding.id == rag && super::super::rag::restores(&approved.set, slot);
            if !restored && !approved.stateless_slots.contains(&slot) {
                owners.insert(binding.id, slot);
            }
        }
        if owners.is_empty() {
            return Ok(Self::default());
        }
        let (Some(journal), Some(session), Some(spec)) = (
            &env.jstate.handle,
            &env.jstate.session,
            &env.request.journal.replay,
        ) else {
            return Err(make_recorder_error("missing Plugin replay history"));
        };
        let records = journal
            .records(spec.parent_run_id)
            .await
            .map_err(make_recorder_error)?;
        let prefix = records
            .get(..session.replayed_prefix_len())
            .ok_or_else(|| make_recorder_error("incomplete Plugin replay history"))?;
        Self::from_prefix(owners, prefix, |slot| plugins[slot].name().to_owned())
    }

    fn from_prefix(
        owners: BTreeMap<PackId, usize>,
        prefix: &[Record],
        name: impl Fn(usize) -> String,
    ) -> Result<Self, Error> {
        // An issued render with its answer beyond the cutoff is new work.
        // Include failures and drops: the implementation may have mutated
        // private state before failing or being interrupted.
        let mut answered = BTreeSet::new();
        let mut used = BTreeSet::new();
        let mut mark = |id: &PackId| {
            if let Some(&slot) = owners.get(id) {
                used.insert(slot);
            }
        };
        // Walk backward to bound the index by in-flight effects, rather
        // than collecting every answer from a long run.
        for record in prefix.iter().rev() {
            let Some(id) = record.effect_id else { continue };
            match record.kind {
                RecordKind::Answer => {
                    answered.insert(id);
                    continue;
                }
                RecordKind::Effect if answered.remove(&id) => {}
                _ => continue,
            }
            if let Some(call) = record.payload.get("ToolCall") {
                let tool = call["tool"]
                    .as_str()
                    .ok_or_else(|| make_recorder_error("invalid recorded tool id"))?;
                mark(&ToolId::parse(tool)?.pack());
            } else if let Some(render) = record.payload.get("Render") {
                let sets = render["offered"]
                    .as_array()
                    .ok_or_else(|| make_recorder_error("invalid recorded render"))?;
                for set in sets {
                    if ["static_set", "dynamic_set"]
                        .iter()
                        .any(|&key| set[key].as_array().is_some_and(|tools| !tools.is_empty()))
                    {
                        mark(&PackId::deserialize(&set["pack"]).map_err(make_recorder_error)?);
                    }
                }
            }
        }
        let blocked = owners
            .into_iter()
            .filter(|(_, slot)| used.contains(slot))
            .map(|(id, slot)| (id, name(slot)))
            .collect();
        Ok(Self { blocked })
    }

    pub(super) fn check(&self, packs: &[PackId]) -> Result<(), Error> {
        // Validate the entire render batch before invoking its first Pack.
        let Some((pack, plugin)) = packs.iter().find_map(|id| self.blocked.get_key_value(id))
        else {
            return Ok(());
        };
        let message = format!(
            "cannot continue Pack `{pack}`: replay skipped work by Plugin `{plugin}` and its private state cannot be reconstructed"
        );
        Err(with_fact(
            Error::from_text(ErrorCode::ToolBackend, message),
            ErrorFact::Reason,
            "replay_plugin_state",
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn row(kind: RecordKind, id: u64, payload: Value) -> Record {
        Record {
            task_id: "0".into(),
            task_seq: 1,
            kind,
            effect_id: Some(id),
            payload,
        }
    }

    #[test]
    fn calls_and_renders_restrict_only_their_plugins_not_names_or_live_requests() {
        let pack = |name| PackId::parse(name).unwrap();
        let owners = BTreeMap::from([
            (pack("counter"), 0),
            (pack("sibling"), 0),
            (pack("shape"), 1),
            (pack("unused"), 2),
            (pack("later"), 3),
        ]);
        let records = [
            row(
                RecordKind::Effect,
                1,
                json!({"ToolCall":{"tool":"counter/add","alias":"unused"}}),
            ),
            row(
                RecordKind::Effect,
                2,
                json!({"Render":{"offered":[
                    {"pack":"shape","static_set":[],"dynamic_set":["shape/get"]},
                    {"pack":"unused","static_set":[],"dynamic_set":[]}
                ]}}),
            ),
            row(RecordKind::Answer, 2, json!({"Render":[]})),
            row(RecordKind::Answer, 1, json!({"ToolCall":{"Ok":{}}})),
            row(
                RecordKind::Effect,
                3,
                json!({"Render":{"offered":[
                    {"pack":"later","static_set":["later/a"],"dynamic_set":[]}
                ]}}),
            ),
        ];
        let guard = Continuation::from_prefix(owners, &records, |_| "same-name".into()).unwrap();
        for id in ["counter", "sibling", "shape"] {
            let error = guard.check(&[pack("unused"), pack(id)]).unwrap_err();
            assert_eq!(error.facts[&ErrorFact::Reason], "replay_plugin_state");
        }
        guard
            .check(&["unused", "later", "std", "user"].map(pack))
            .unwrap();
    }
}
