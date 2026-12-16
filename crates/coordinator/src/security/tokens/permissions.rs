//! An API token's permission lists, as stock's create request names them: `cluster_permissions`
//! (actions or groups) and `index_permissions` (`index_pattern` and `allowed_actions` each), read
//! into the role the token's identity carries
//! ([ADR 0172](../../../../../docs/adr/0172-on-behalf-of-and-api-tokens.md)).

use oss_doc::mapping::json::Json;

use crate::security::Role;

/// The most cluster permissions one token holds.
pub const MAX_CLUSTER: usize = 32;
/// The most index permissions one token holds.
pub const MAX_INDEX: usize = 16;
/// The most patterns or actions in one index permission.
pub const MAX_ITEMS: usize = 32;
/// The longest action, group or pattern, in bytes.
pub const MAX_ITEM_BYTES: usize = 256;

/// A token's permission lists as asked for and stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lists {
    /// `cluster_permissions`.
    pub cluster: Vec<String>,
    /// `index_permissions`: each permission's patterns and actions.
    pub index: Vec<(Vec<String>, Vec<String>)>,
}

fn strings(value: &Json, max: usize, what: &str) -> Result<Vec<String>, String> {
    let Json::Arr(items) = value else {
        // ALLOC: error path; one message.
        return Err(format!("{what} is a list of strings"));
    };
    if items.len() > max {
        // ALLOC: error path; one message.
        return Err(format!("{what} holds at most {max} entries"));
    }
    items
        .iter()
        .map(|i| match i {
            Json::Str(s) if !s.is_empty() && s.len() <= MAX_ITEM_BYTES => Ok(s.clone()),
            // ALLOC: error path; one message.
            _ => Err(format!(
                "{what} holds strings of 1 to {MAX_ITEM_BYTES} bytes"
            )),
        })
        // ALLOC: one request's lists, at most the 4 KiB body.
        .collect()
}

impl Lists {
    /// Whether no permission is listed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cluster.is_empty() && self.index.is_empty()
    }

    /// Reads `cluster_permissions`.
    ///
    /// # Errors
    ///
    /// Why the value is refused.
    pub fn read_cluster(&mut self, value: &Json) -> Result<(), String> {
        self.cluster = strings(value, MAX_CLUSTER, "cluster_permissions")?;
        Ok(())
    }

    /// Reads `index_permissions`: objects with `index_pattern` and `allowed_actions`, both
    /// required and not empty.
    ///
    /// # Errors
    ///
    /// Why the value is refused.
    pub fn read_index(&mut self, value: &Json) -> Result<(), String> {
        let Json::Arr(items) = value else {
            // ALLOC: error path; one message.
            return Err("index_permissions is a list of objects".to_owned());
        };
        if items.len() > MAX_INDEX {
            // ALLOC: error path; one message.
            return Err(format!(
                "index_permissions holds at most {MAX_INDEX} entries"
            ));
        }
        // ALLOC: one request's lists, at most the 4 KiB body.
        let mut index = Vec::new();
        for item in items {
            let Json::Obj(members) = item else {
                // ALLOC: error path; one message.
                return Err("index_permissions is a list of objects".to_owned());
            };
            // ALLOC: one permission's lists, at most the 4 KiB body.
            let (mut patterns, mut actions) = (Vec::new(), Vec::new());
            for (key, value) in members {
                match key.as_str() {
                    "index_pattern" => patterns = strings(value, MAX_ITEMS, "index_pattern")?,
                    "allowed_actions" => actions = strings(value, MAX_ITEMS, "allowed_actions")?,
                    other => {
                        // ALLOC: error path; one message.
                        return Err(format!(
                            "an index permission holds index_pattern and allowed_actions, not [{other}]"
                        ));
                    }
                }
            }
            if patterns.is_empty() || actions.is_empty() {
                return Err(
                    // ALLOC: error path; one message.
                    "an index permission needs index_pattern and allowed_actions".to_owned(),
                );
            }
            index.push((patterns, actions));
        }
        self.index = index;
        Ok(())
    }

    /// The members to store or list: `"cluster_permissions":[...],"index_permissions":[...]`.
    #[must_use]
    pub fn to_members(&self) -> Vec<(String, Json)> {
        let list = |items: &[String]| {
            // ALLOC: one stored or listed token's lists.
            Json::Arr(items.iter().map(|s| Json::Str(s.clone())).collect())
        };
        let index = self
            .index
            .iter()
            .map(|(patterns, actions)| {
                // ALLOC: one stored or listed token's lists.
                Json::Obj(vec![
                    // ALLOC: one stored or listed token's lists.
                    ("index_pattern".to_owned(), list(patterns)),
                    // ALLOC: one stored or listed token's lists.
                    ("allowed_actions".to_owned(), list(actions)),
                ])
            })
            // ALLOC: one stored or listed token's lists.
            .collect();
        vec![
            ("cluster_permissions".to_owned(), list(&self.cluster)),
            // ALLOC: one stored or listed token's lists.
            ("index_permissions".to_owned(), Json::Arr(index)),
        ]
    }

    /// The role these lists grant, as a stored role with the same lists would.
    #[must_use]
    pub fn role(&self) -> Role {
        let mut members = self.to_members();
        // A stored role names its patterns `index_patterns`.
        if let Some((_, Json::Arr(items))) = members.get_mut(1) {
            for item in items {
                if let Json::Obj(fields) = item {
                    for (key, _) in fields.iter_mut().filter(|(k, _)| k == "index_pattern") {
                        "index_patterns".clone_into(key);
                    }
                }
            }
        }
        Role::from_doc(&Json::Obj(members))
    }
}
