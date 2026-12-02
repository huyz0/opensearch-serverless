//! A `join` field's value, as `ParentJoinFieldMapper.parse` (modules/parent-join,
//! OpenSearch 3.10.0) reads it: a relation name, or `{"name": ..., "parent": ...}`.
//! The name is one term of the field; a child adds its parent's id, and a parent
//! its own `_id`, as one term of `<field>#<parent name>` (`ParentIdFieldMapper`).

use crate::mapping::json::java_number;
use crate::mapping::{Leaf, MappingError, relations_of};

use super::reader::Tok;
use super::values::FieldValue;
use super::walk::Parser;

/// `unknown field name [<key>] in join field [<field>]`.
fn unknown_key(key: &str, field: &str) -> MappingError {
    // ALLOC: error path; one message.
    MappingError::illegal_argument(&format!(
        "unknown field name [{key}] in join field [{field}]"
    ))
}

/// OpenSearch's `XContentParser.Token` name of a value token, which Java's
/// message prints (not Jackson's).
fn xcontent_name(tok: &Tok) -> &'static str {
    match tok {
        Tok::Num(_) => "VALUE_NUMBER",
        Tok::Bool(_) => "VALUE_BOOLEAN",
        Tok::Null => "VALUE_NULL",
        other => other.jackson_name(),
    }
}

impl Parser<'_, '_> {
    /// The value of the join field `leaf`, named `full`, at its first token.
    pub(super) fn join_value(
        &mut self,
        leaf: &Leaf,
        full: &str,
        tok: Tok,
    ) -> Result<(), MappingError> {
        let (name, parent) = match tok {
            Tok::Str(s) => (Some(s), None),
            Tok::BeginObject => self.join_object(full)?,
            other => {
                // ALLOC: error path; one message.
                return Err(MappingError::illegal_state(&format!(
                    "[null] expected START_OBJECT or VALUE_STRING but was: {}",
                    xcontent_name(&other)
                )));
            }
        };
        let relations = relations_of(leaf);
        let Some(name) = name else {
            if relations.is_empty() {
                // ALLOC: error path; one message.
                return Err(MappingError::illegal_argument(&format!(
                    "unknown join name [null] for field [{full}]"
                )));
            }
            return Err(MappingError::null_pointer(
                "Cannot invoke \"String.equals(Object)\" because \"name\" is null",
            ));
        };
        let as_parent = relations.iter().any(|(p, _)| *p == name);
        let child_of = relations
            .iter()
            .find(|(_, children)| children.contains(&name))
            .map(|(p, _)| p);
        if !as_parent && child_of.is_none() {
            // ALLOC: error path; one message.
            return Err(MappingError::illegal_argument(&format!(
                "unknown join name [{name}] for field [{full}]"
            )));
        }
        // ALLOC: at most three fields a document's join value.
        let mut add = Vec::with_capacity(3);
        if let Some(parent_name) = child_of {
            let Some(parent) = parent else {
                // ALLOC: error path; one message.
                return Err(MappingError::illegal_argument(&format!(
                    "[parent] is missing for join field [{full}]"
                )));
            };
            if self.routed == Some(false) {
                // ALLOC: error path; one message.
                return Err(MappingError::illegal_argument(&format!(
                    "[routing] is missing for join field [{full}]"
                )));
            }
            // ALLOC: one field name; as above.
            add.push((format!("{full}#{parent_name}"), parent));
        }
        if as_parent {
            // ALLOC: one field name and the document's id; as above.
            add.push((format!("{full}#{name}"), self.id.to_owned()));
        }
        // ALLOC: one field name; as above.
        add.push((full.to_owned(), name));
        // A second value adds the same fields again, whose sorted doc
        // values Lucene refuses at the first.
        if let Some((field, _)) = add
            .iter()
            .find(|(f, _)| self.out.fields.iter().any(|(n, _)| n == f))
        {
            // ALLOC: error path; one message.
            return Err(MappingError::illegal_argument(&format!(
                "DocValuesField \"{field}\" appears more than once in this document (only one value is allowed per field)"
            )));
        }
        for (field, term) in add {
            // ALLOC: as above.
            self.out.fields.push((field, FieldValue::JoinKey(term)));
        }
        Ok(())
    }

    /// The object form, after its `{`: Java's loop keeps the last string
    /// of `name` and of `parent`, reads a number only as `parent`, refuses
    /// a string or number under any other key, and passes over the rest.
    /// A nested object is skipped whole, where Java's loop would end at its
    /// end.
    fn join_object(
        &mut self,
        full: &str,
    ) -> Result<(Option<String>, Option<String>), MappingError> {
        let (mut name, mut parent) = (None, None);
        // ALLOC: none until a key is read; one key at a time.
        let mut key = String::new();
        loop {
            match self.reader.next()? {
                Tok::EndObject | Tok::Eof => break,
                Tok::Key(k) => key = k,
                Tok::Str(s) => match key.as_str() {
                    "name" => name = Some(s),
                    "parent" => parent = Some(s),
                    _ => return Err(unknown_key(&key, full)),
                },
                Tok::Num(t) if key == "parent" => parent = Some(java_number(&t)),
                Tok::Num(_) => return Err(unknown_key(&key, full)),
                Tok::BeginObject => self.reader.skip_children(&Tok::BeginObject)?,
                _ => {}
            }
        }
        Ok((name, parent))
    }
}
