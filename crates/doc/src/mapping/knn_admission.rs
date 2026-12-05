//! New Faiss HNSW contracts require an implementation, while stored fields retain theirs.

use super::json::Json;
use super::{FieldType, Leaf, Mapper, Mapping, MappingError, Object, ParseOptions, Value};

pub(super) struct Update<'a> {
    pub mapping: &'a Mapping,
    pub reserve: &'a mut dyn FnMut(usize) -> Result<(), MappingError>,
}

impl Mapping {
    /// Parse an update against this stored mapping, retaining legacy field contracts.
    /// Callers account for parsing and comparison heap as for other mapping parsing.
    /// Use [`Self::parse_update_with_reservation`] for a node-budgeted comparison.
    ///
    /// # Errors
    /// As [`Self::parse_with`], including a new unsupported Faiss HNSW field.
    pub fn parse_update(&self, body: &[u8], options: ParseOptions) -> Result<Self, MappingError> {
        self.parse_update_with_reservation(body, options, &mut |_| Ok(()))
    }

    /// As [`Self::parse_update`], reserving each comparison's temporary heap
    /// immediately before that comparison. Ordinary no-template updates do not call it.
    /// A caller can replace its previous comparison permit when called again.
    ///
    /// # Errors
    /// Mapping admission or the caller's reservation refusal.
    pub fn parse_update_with_reservation(
        &self,
        body: &[u8],
        options: ParseOptions,
        reserve: &mut dyn FnMut(usize) -> Result<(), MappingError>,
    ) -> Result<Self, MappingError> {
        Self::parse_inner(
            body,
            options,
            false,
            false,
            Some(Update {
                mapping: self,
                reserve,
            }),
        )
    }

    pub(super) fn check_new_faiss_hnsw(
        &self,
        previous: Option<Update<'_>>,
    ) -> Result<(), MappingError> {
        object(&self.root, previous.as_ref().map(|p| &p.mapping.root))?;
        if !self.templates.iter().any(|t| t.selects_faiss_hnsw()) {
            return Ok(());
        }
        let Some(previous) = previous else {
            return Err(refusal());
        };
        let old = &previous.mapping.templates;
        if self.templates.len() < old.len() {
            return Err(template_change());
        }
        if self.templates[old.len()..]
            .iter()
            .any(|t| t.selects_faiss_hnsw())
        {
            return Err(refusal());
        }
        // Keep the old prefix and its priorities; a new lower-priority
        // non-Faiss template cannot widen the retained Faiss contracts.
        for (a, b) in old.iter().zip(&self.templates) {
            if !a.equivalent_with_reservation(b, previous.reserve)? {
                return Err(template_change());
            }
        }
        Ok(())
    }
}

fn template_change() -> MappingError {
    MappingError::unsupported(
        "changes to the retained Faiss HNSW dynamic-template prefix; preserve the existing prefix or reindex with explicit Lucene fields",
    )
}

fn selected(leaf: &Leaf) -> bool {
    leaf.ty() == FieldType::Knn
        && matches!(leaf.get("method"), Some(Value::Method(m)) if m.name == "hnsw" && m.engine.as_deref().unwrap_or("faiss") == "faiss")
}

fn object(next: &Object, previous: Option<&Object>) -> Result<(), MappingError> {
    for (name, mapper) in next.children() {
        let old = previous.and_then(|p| p.child(name));
        match mapper {
            Mapper::Object(child) => object(
                child,
                match old {
                    Some(Mapper::Object(p)) => Some(p),
                    _ => None,
                },
            )?,
            Mapper::Leaf(child) => leaf(
                child,
                match old {
                    Some(Mapper::Leaf(p)) => Some(p),
                    _ => None,
                },
            )?,
        }
    }
    Ok(())
}

fn leaf(next: &Leaf, previous: Option<&Leaf>) -> Result<(), MappingError> {
    if selected(next) && !previous.is_some_and(selected) {
        return Err(refusal());
    }
    for (name, child) in next.multi_fields() {
        let old = previous.and_then(|p| {
            p.multi_fields()
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, p)| p)
        });
        leaf(child, old)?;
    }
    Ok(())
}

fn refusal() -> MappingError {
    MappingError::unsupported(
        "new [faiss] [hnsw] fields require native Faiss graph storage, which this node does not provide; use explicit [lucene] HNSW and reindex to change an existing field",
    )
}

pub(super) fn template_selects(node: &[(String, Json)]) -> bool {
    let get = |key: &str| node.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    let method = get("method");
    let name = method.and_then(|m| m.get("name"));
    let engine = method.and_then(|m| m.get("engine"));
    let hnsw = matches!(name, Some(Json::Str(n)) if n.eq_ignore_ascii_case("hnsw") || n.contains("{name}"));
    let faiss = engine.is_none()
        || matches!(engine, Some(Json::Str(e)) if e.eq_ignore_ascii_case("faiss") || e.contains("{name}"));
    (hnsw && faiss) || node.iter().any(|(key,value)| {
        matches!(key.as_str(), "properties" | "fields")
            && matches!(value, Json::Obj(fields) if fields.iter().any(|(_,field)|matches!(field, Json::Obj(members) if template_selects(members))))
    })
}
