//! `FROM a, b`: the fields of every named index, the first index's type for a name in several.

use oss_query::Mapping;
use serde_json::{Map, Value};

use super::{SqlFailure, SqlService};

impl SqlService {
    /// The mapping of several indices as one: one mapping read each (the statement names at
    /// most a few), a field of a later index added when the earlier ones lack it.
    pub(super) fn merged_mapping(&self, names: &[String]) -> Result<Mapping, SqlFailure> {
        let mut props = Map::new();
        for name in names {
            let json = self.backend.mapping(name)?;
            if let Some(Value::Object(own)) = json.get("properties") {
                for (field, def) in own {
                    props.entry(field.clone()).or_insert_with(|| def.clone());
                }
            }
        }
        let merged = Value::Object(Map::from_iter([(
            "properties".to_owned(),
            Value::Object(props),
        )]));
        Mapping::from_json(&merged)
            .map_err(|e| SqlFailure::Body(e.status(), e.to_json().to_string().into_bytes()))
    }
}
