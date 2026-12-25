//! The parts of a search hit with their own encoding: the nested identity,
//! a highlight field, an explanation and the shard target.
//!
//! Ported from 3.10.0's `server/src/main/java/org/opensearch/search/SearchHit.java`
//! (`NestedIdentity`), `.../search/fetch/subphase/highlight/HighlightField.java`,
//! `.../common/lucene/Lucene.java` (`readExplanation`, `writeExplanation`)
//! and `.../search/SearchShardTarget.java`.

use oss_transport::WireError;
use oss_transport::stream::{Input, Output};

use super::wire::{
    preallocated, read_double, read_float, read_optional_text, read_text, write_double,
    write_float, write_optional_text, write_text,
};
use crate::Error;
use crate::shard::ShardId;

/// How deep inner hits, nested identities and explanations may each nest:
/// a hit's inner hits count one level a hit, and a hit's explanation and
/// nested identity count from zero on their own. Stock sets no bound; each
/// nests a few levels in practice, and a deeper one would overflow a reader
/// thread's stack.
pub const MAX_DEPTH: usize = 32;

/// One level deeper, or an error past [`MAX_DEPTH`].
pub(crate) fn deeper(depth: usize, what: &'static str) -> Result<usize, Error> {
    if depth >= MAX_DEPTH {
        return Err(Error::Wire(WireError::TooLarge {
            what,
            limit: MAX_DEPTH as u64,
            actual: depth.saturating_add(1) as u64,
        }));
    }
    Ok(depth.saturating_add(1))
}

/// Where a nested hit sits inside its root document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedIdentity {
    /// The nested field.
    pub field: Option<String>,
    /// The offset inside the field's array.
    pub offset: i32,
    /// The identity one level further down.
    pub child: Option<Box<NestedIdentity>>,
}

impl NestedIdentity {
    /// `NestedIdentity(StreamInput)`.
    ///
    /// # Errors
    ///
    /// A wire error for bytes that break the encoding or nest too deep.
    pub fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let depth = deeper(depth, "a nested identity")?;
        let field = read_optional_text(input, "a nested field")?;
        let offset = input.int("a nested offset")?;
        let child = if input.bool("a nested child")? {
            Some(Box::new(Self::read(input, depth)?))
        } else {
            None
        };
        Ok(Self {
            field,
            offset,
            child,
        })
    }

    /// `NestedIdentity.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_optional_text(out, self.field.as_deref())?;
        out.int(self.offset)?;
        match &self.child {
            Some(child) => {
                out.bool(true)?;
                child.write(out)
            }
            None => {
                out.bool(false)?;
                Ok(())
            }
        }
    }
}

/// A field's highlighted fragments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightField {
    /// The field.
    pub name: String,
    /// The fragments, none when the highlighter gave none.
    pub fragments: Option<Vec<String>>,
}

impl HighlightField {
    /// `HighlightField(StreamInput)`.
    ///
    /// # Errors
    ///
    /// A wire error for bytes that break the encoding.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let name = input.string("a highlight field")?;
        let fragments = if input.bool("highlight fragments")? {
            let count = input.count(4, "highlight fragments")?;
            // ALLOC: up to `PREALLOC` items up front, then only as items decode.
            let mut fragments = preallocated(count);
            for _ in 0..count {
                fragments.push(read_text(input, "a highlight fragment")?);
            }
            Some(fragments)
        } else {
            None
        };
        Ok(Self { name, fragments })
    }

    /// `HighlightField.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.name)?;
        match &self.fragments {
            Some(fragments) => {
                out.bool(true)?;
                out.count(fragments.len())?;
                for fragment in fragments {
                    write_text(out, fragment)?;
                }
            }
            None => out.bool(false)?,
        }
        Ok(())
    }
}

/// The value of a matching explanation, by the number type Java held.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExplanationValue {
    /// Type 0.
    Float(f32),
    /// Type 1.
    Double(f64),
    /// Type 2: any other `Number`, as a long.
    Long(i64),
}

/// A Lucene `Explanation`.
#[derive(Debug, Clone, PartialEq)]
pub struct Explanation {
    /// The value, for a match; none for a no-match.
    pub value: Option<ExplanationValue>,
    /// The description.
    pub description: String,
    /// The details.
    pub details: Vec<Explanation>,
}

impl Explanation {
    /// `Lucene.readExplanation`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a number type past the three stock
    /// writes; a wire error for bytes that break the encoding or nest too
    /// deep.
    pub fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let depth = deeper(depth, "an explanation")?;
        let matched = input.bool("an explanation match")?;
        let description = input.string("an explanation")?;
        let count = input.count(3, "explanation details")?;
        // ALLOC: up to `PREALLOC` items up front, then only as items decode.
        let mut details = preallocated(count);
        for _ in 0..count {
            details.push(Self::read(input, depth)?);
        }
        let value = if matched {
            Some(match input.byte("an explanation value type")? {
                0 => ExplanationValue::Float(read_float(input, "an explanation value")?),
                1 => ExplanationValue::Double(read_double(input, "an explanation value")?),
                2 => ExplanationValue::Long(input.zlong("an explanation value")?),
                other => {
                    return Err(Error::unsupported(
                        "an explanation value type",
                        other.to_string(),
                    ));
                }
            })
        } else {
            None
        };
        Ok(Self {
            value,
            description,
            details,
        })
    }

    /// `Lucene.writeExplanation`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.bool(self.value.is_some())?;
        out.string(&self.description)?;
        out.count(self.details.len())?;
        for detail in &self.details {
            detail.write(out)?;
        }
        match self.value {
            Some(ExplanationValue::Float(value)) => {
                out.byte(0)?;
                write_float(out, value)?;
            }
            Some(ExplanationValue::Double(value)) => {
                out.byte(1)?;
                write_double(out, value)?;
            }
            Some(ExplanationValue::Long(value)) => {
                out.byte(2)?;
                out.zlong(value)?;
            }
            None => {}
        }
        Ok(())
    }
}

/// `SearchShardTarget`: the node and shard a hit or result came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardTarget {
    /// The node id.
    pub node_id: Option<String>,
    /// The shard.
    pub shard: ShardId,
    /// The remote cluster's alias.
    pub cluster_alias: Option<String>,
}

impl ShardTarget {
    /// `SearchShardTarget(StreamInput)`.
    ///
    /// # Errors
    ///
    /// A wire error for bytes that break the encoding.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let node_id = if input.bool("a shard target node")? {
            Some(read_text(input, "a shard target node")?)
        } else {
            None
        };
        let shard = ShardId::read(input)?;
        let cluster_alias = input.optional_string("a shard target cluster")?;
        Ok(Self {
            node_id,
            shard,
            cluster_alias,
        })
    }

    /// `SearchShardTarget.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match &self.node_id {
            Some(node) => {
                out.bool(true)?;
                write_text(out, node)?;
            }
            None => out.bool(false)?,
        }
        self.shard.write(out)?;
        out.optional_string(self.cluster_alias.as_deref())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_explanation_value_is_refused() {
        // Match, empty description, no details, value type 3.
        assert_eq!(
            Explanation::read(&mut Input::new(&[1, 0, 0, 3]), 0).unwrap_err(),
            Error::unsupported("an explanation value type", "3")
        );
    }

    #[test]
    fn every_explanation_value_and_shard_target_round_trips() {
        for value in [
            Some(ExplanationValue::Float(1.5)),
            Some(ExplanationValue::Double(-2.5)),
            Some(ExplanationValue::Long(-7)),
            None,
        ] {
            let explanation = Explanation {
                value,
                description: "d".into(),
                details: Vec::new(),
            };
            let mut buf = Vec::new();
            explanation.write(&mut Output::new(&mut buf, 64)).unwrap();
            assert_eq!(
                Explanation::read(&mut Input::new(&buf), 0).unwrap(),
                explanation
            );
        }
        let target = ShardTarget {
            node_id: None,
            shard: ShardId {
                index: crate::shard::Index {
                    name: "i".into(),
                    uuid: "u".into(),
                },
                id: 0,
            },
            cluster_alias: Some("c".into()),
        };
        let mut buf = Vec::new();
        target.write(&mut Output::new(&mut buf, 64)).unwrap();
        assert_eq!(ShardTarget::read(&mut Input::new(&buf)).unwrap(), target);
        let field = HighlightField {
            name: "f".into(),
            fragments: None,
        };
        let mut buf = Vec::new();
        field.write(&mut Output::new(&mut buf, 64)).unwrap();
        assert_eq!(HighlightField::read(&mut Input::new(&buf)).unwrap(), field);
    }

    #[test]
    fn nesting_past_the_bound_is_refused() {
        // Each level: no field (-1), offset 0, a child.
        let mut bytes = Vec::new();
        for _ in 0..=MAX_DEPTH {
            bytes.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 1]);
        }
        assert!(matches!(
            NestedIdentity::read(&mut Input::new(&bytes), 0),
            Err(Error::Wire(WireError::TooLarge { .. }))
        ));
    }
}
