//! Render leaf parameters, retaining stored format provenance.

use super::json::write_str;
use super::types::TEXT_ORDER;
use super::{FieldType, Leaf};

impl Leaf {
    /// Writes the field's body (inside its name) as `toXContent` does
    /// without `include_defaults`.
    pub fn write_body(&self, out: &mut String) {
        out.push_str("{\"type\":");
        write_str(out, self.type_name());
        if let Some(value) = &self.constant {
            out.push_str(",\"value\":");
            write_str(out, value);
            out.push('}');
            return;
        }
        let defs = self.ty.defs();
        if self.ty == FieldType::Text {
            for name in TEXT_ORDER {
                if *name == "fields" {
                    self.write_multi_fields(out);
                } else if let Some(i) = defs.iter().position(|d| d.name == *name) {
                    self.write_param(i, out);
                }
            }
        } else if self.ty == FieldType::GeoShape {
            self.write_shape_body(out);
            return;
        } else {
            for i in 0..defs.len() {
                self.write_param(i, out);
            }
            self.write_multi_fields(out);
        }
        super::copy_to::write(&self.copy_to, out);
        out.push('}');
    }

    pub(super) fn write_multi_fields(&self, out: &mut String) {
        if self.fields.is_empty() {
            return;
        }
        out.push_str(",\"fields\":{");
        for (n, (name, leaf)) in self.fields.iter().enumerate() {
            if n > 0 {
                out.push(',');
            }
            write_str(out, name);
            out.push(':');
            leaf.write_body(out);
        }
        out.push('}');
    }

    pub(super) fn write_param(&self, i: usize, out: &mut String) {
        let defs = self.ty.defs();
        let (Some(def), Some(value)) = (defs.get(i), self.values.get(i)) else {
            return;
        };
        let write = match (self.ty, def.name) {
            // `TextParams.Analyzers`' serializer checks.
            (FieldType::Text, "analyzer") => {
                self.configured(i)
                    || Some(value) != self.get("search_analyzer")
                    || Some(value) != self.get("search_quote_analyzer")
            }
            (FieldType::Text, "search_analyzer") => {
                self.configured(i) || Some(value) != self.get("search_quote_analyzer")
            }
            // `index` has no effect on a geometry field and is not written
            // back: the geometry builder's own `indexed` shadows the one
            // `index` sets.
            (FieldType::GeoPoint | FieldType::GeoShape, "index") => false,
            (FieldType::Join, _) => true,
            // `WildcardFieldMapper`'s `doc_values` is `alwaysSerialize`.
            (FieldType::Wildcard, "doc_values") => true,
            _ => self.configured(i),
        };
        if !write {
            return;
        }
        out.push(',');
        write_str(out, def.name);
        out.push(':');
        if (self.ty, def.name) == (FieldType::GeoShape, "orientation") {
            // The enum's name, as `XContentBuilder` writes an enum.
            write_str(out, if value.flag() { "RIGHT" } else { "LEFT" });
            return;
        }
        if def.name == "method" && self.write_stored_knn_method(value, out) {
            return;
        }
        value.write_json(out);
    }
}
