//! How an exact-only vector field's binary doc value holds its components.

use crate::mapping::{Leaf, Value};

/// How an exact-only vector's binary doc value holds its components:
/// `VectorField` and its serializers in the k-NN plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExactKind {
    /// Four big-endian bytes a component.
    Float,
    /// An IEEE half float a component, low byte first.
    HalfFloat,
    /// A byte a component: `byte`, and `binary`'s packed bits.
    Bytes,
}

impl ExactKind {
    /// The encoding of `leaf`'s `data_type`.
    pub(super) fn of(leaf: &Leaf) -> Self {
        match leaf.get("data_type") {
            Some(Value::Str(t)) if t == "BYTE" || t == "BINARY" => Self::Bytes,
            Some(Value::Str(t)) if t == "HALF_FLOAT" => Self::HalfFloat,
            _ => Self::Float,
        }
    }
}
