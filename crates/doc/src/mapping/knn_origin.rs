//! Retain historical omitted engine tokens when stored mappings are rewritten.

use super::{Leaf, Mapper, Mapping, Object, Value};

impl Mapping {
    pub(super) fn preserve_stored_engine_omissions(mut self, stored: bool) -> Self {
        if stored {
            object(&mut self.root);
        }
        self
    }
}

fn object(node: &mut Object) {
    for (_, mapper) in node.children_mut() {
        match mapper {
            Mapper::Object(child) => object(child),
            Mapper::Leaf(field) => leaf(field),
        }
    }
}

fn leaf(field: &mut Leaf) {
    field.stored_engine_omitted =
        matches!(field.get("method"), Some(Value::Method(method)) if method.engine.is_none());
    for (_, child) in &mut field.fields {
        leaf(child);
    }
}

// Rendering origin is not a mapper parameter value.
impl PartialEq for Leaf {
    fn eq(&self, other: &Self) -> bool {
        self.ty == other.ty
            && self.values == other.values
            && self.fields == other.fields
            && self.copy_to == other.copy_to
    }
}

impl Leaf {
    pub(super) fn write_stored_knn_method(&self, value: &Value, out: &mut String) -> bool {
        if self.stored_engine_omitted
            && let Value::Method(method) = value
            && method.engine.is_none()
        {
            method.write_omitted_engine(out);
            return true;
        }
        false
    }
}
