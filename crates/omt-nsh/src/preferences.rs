// Use the same per-home preferences as Tauri. Neither legacy harness config nor
// approval flags belong in the renderer or in our write patch.
use crate::{Bridge, Reply};
use omt_harness::harness::{descriptor_of, validate_model_id};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const KEY: &str = "tauri:harness";

fn project(filters: &Value) -> Value {
    let default = filters["defaultHarness"]
        .as_str()
        .filter(|id| descriptor_of(id).is_some());
    let models: BTreeMap<_, _> = filters["models"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, model)| {
            descriptor_of(id).is_some()
                && model.as_str().is_some_and(|m| validate_model_id(m).is_ok())
        })
        .collect();
    json!({"defaultHarness":default,"models":models})
}

fn patch(filters: &Value, harness: &str, model: &str) -> Value {
    let mut models = filters["models"].as_object().cloned().unwrap_or_default();
    if model.is_empty() {
        models.remove(harness);
    } else {
        models.insert(harness.to_string(), json!(model));
    }
    // filters-set merges at the top level. An empty map clears the last entry.
    json!({"defaultHarness":harness, "models":models})
}

impl Bridge {
    fn read_filters(&mut self, home_id: &str) -> Reply {
        self.session.call(
            &self.dir,
            "ui/filters-get",
            json!({"homeId":home_id,"key":KEY}),
        )
    }

    pub fn preferences(&mut self, home_id: &str) -> Reply {
        Ok(project(&self.read_filters(home_id)?["filters"]))
    }

    pub fn remember_model(&mut self, home_id: &str, harness: &str, model: &str) -> Reply {
        let current = self.read_filters(home_id)?;
        let filters = patch(&current["filters"], harness, model);
        self.session.call(
            &self.dir,
            "ui/filters-set",
            json!({"homeId":home_id,"key":KEY,"filters":filters}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_only_valid_dispatch_defaults() {
        let raw = json!({"approvalAck":{"pi":true},"harness":{"type":"dsh"},
            "defaultHarness":"pi","models":{"pi":"local/one","omp":"--flag","other":"unknown"}});
        assert_eq!(
            project(&raw),
            json!({"defaultHarness":"pi","models":{"pi":"local/one"}})
        );
    }

    #[test]
    fn changes_only_selected_model_and_clears_last_entry() {
        let raw = json!({"models":{"omp":"two","pi":"one"},"approvalAck":{"pi":true}});
        let updated = patch(&raw, "pi", "local/three");
        assert_eq!(
            updated,
            json!({"defaultHarness":"pi","models":{"omp":"two","pi":"local/three"}})
        );
        let cleared = patch(&updated, "pi", "");
        assert_eq!(cleared["models"], json!({"omp":"two"}));
        assert_eq!(patch(&cleared, "omp", "")["models"], json!({}));
    }
}
