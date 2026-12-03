//! `copy_to`: a field's value indexed again in the fields it names
//! (`DocumentParser.parseCopyFields`).

use crate::mapping::json::Json;
use crate::mapping::{FieldType, Leaf, Mapper, Mapping, MappingError};

use super::lookup::get_mapper;
use super::reader::Tok;
use super::walk::Parser;

impl<'m> Parser<'m, '_> {
    /// The fields `leaf` copies into, each a plain field the mapping has.
    fn copy_targets<'a>(
        &self,
        leaf: &'a Leaf,
        full: &str,
    ) -> Result<Vec<(&'a str, &'m Leaf)>, MappingError> {
        let mapping: &'m Mapping = self.mapping;
        // ALLOC: document parse path; one entry a `copy_to` name, bounded by the mapping.
        let mut targets: Vec<(&'a str, &'m Leaf)> = Vec::new();
        for target in leaf.copy_to() {
            // ALLOC: document parse or error path; one part a segment of a target's name.
            let parts: Vec<&str> = target.split('.').collect();
            match get_mapper(Some(mapping.root()), &parts) {
                Some(Mapper::Leaf(l)) if !matches!(l.ty(), FieldType::Knn | FieldType::Join) => {
                    // ALLOC: document parse path; one target a `copy_to` name, bounded by the mapping.
                    targets.push((target.as_str(), l));
                }
                // ALLOC: error path; one message.
                _ => {
                    return Err(MappingError::unsupported(&format!(
                        "a [copy_to] from [{full}] into [{target}], which the mapping does not have as a plain field"
                    )));
                }
            }
        }
        Ok(targets)
    }

    /// The value of `leaf`, indexed in it and in each `copy_to` target.
    pub(super) fn parse_copying(
        &mut self,
        leaf: &Leaf,
        full: &str,
        tok: Tok,
    ) -> Result<(), MappingError> {
        match leaf.ty() {
            FieldType::GeoPoint => return self.geo_value(leaf, full, tok),
            FieldType::GeoShape => return self.shape_value(leaf, full, tok),
            _ => {}
        }
        let targets = self.copy_targets(leaf, full)?;
        if matches!(tok, Tok::BeginObject | Tok::BeginArray) {
            return self.index_field(leaf, full, tok);
        }
        self.index_field(leaf, full, tok.clone())?;
        for (name, target) in targets {
            if target.ty() == FieldType::GeoShape {
                // Inside a copy nothing copies on: the target's own
                // `copy_to` is not followed.
                let json = self.reader.read_value(tok.clone())?;
                self.shape_json(target, name, &json)?;
                continue;
            }
            self.index_field(target, name, tok.clone())?;
        }
        Ok(())
    }

    /// A `geo_point` value, already read, indexed in each `copy_to` target
    /// of `leaf`.
    pub(super) fn copy_geo(
        &mut self,
        leaf: &Leaf,
        full: &str,
        json: &Json,
    ) -> Result<(), MappingError> {
        for (name, target) in self.copy_targets(leaf, full)? {
            if target.ty() != FieldType::GeoPoint {
                // ALLOC: error path; one message.
                return Err(MappingError::unsupported(&format!(
                    "a [copy_to] from the geo_point [{full}] into [{name}], which is not a geo_point"
                )));
            }
            self.geo_json(target, name, json)?;
        }
        Ok(())
    }

    /// A `geo_shape` value, already read, indexed in each `copy_to` target
    /// of `leaf`.
    pub(super) fn copy_shape(
        &mut self,
        leaf: &Leaf,
        full: &str,
        json: &Json,
    ) -> Result<(), MappingError> {
        for (name, target) in self.copy_targets(leaf, full)? {
            if target.ty() != FieldType::GeoShape {
                // ALLOC: error path; one message.
                return Err(MappingError::unsupported(&format!(
                    "a [copy_to] from the geo_shape [{full}] into [{name}], which is not a geo_shape"
                )));
            }
            self.shape_json(target, name, json)?;
        }
        Ok(())
    }
}
