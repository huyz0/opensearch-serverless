//! `Mapping` and `DocumentMapperParser.parse`: a mapping source read into
//! the root object, the metadata fields and `_meta`; `Mapping.merge` with
//! `MAPPING_UPDATE`; and `Mapping.toXContent`, the bytes the cluster
//! state carries.

use std::borrow::Cow;

use oss_doc::mapping::json::Json;

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::java_hash;
use crate::metadata::Metadata;
use crate::node::{self, Members};
use crate::root::Root;
use crate::validate;
use crate::write::Out;

/// The one mapping type of an index.
pub const SINGLE_MAPPING_NAME: &str = "_doc";

/// A parsed mapping.
#[derive(Clone, Debug)]
pub(crate) struct Mapping {
    pub root: Root,
    pub metadata: Metadata,
    /// `_meta`, its members in Java `HashMap` order.
    meta: Option<Members>,
    /// `DocumentMapper.mappingSource`, once settled: written when the
    /// `DocumentMapper` is built, before `fixRedundantIncludes` changes the
    /// nested objects it shares with it.
    written: Option<String>,
}

/// What a mapping source is: one Java already holds (read with
/// `MAPPING_RECOVERY`), or an update to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Existing,
    Update,
}

impl Mapping {
    /// `DocumentMapperParser.parse(type, source)`: `existing_type` is the
    /// type of the mapping the index holds, for `resolveDocumentType`.
    pub(crate) fn parse(
        ctx: &IndexContext,
        type_name: &str,
        existing_type: Option<&str>,
        source: &Json,
        kind: Source,
    ) -> Result<Self> {
        let Json::Obj(root) = source else {
            return Err(Failure::unsupported(
                "a mapping source that is not an object",
            ));
        };
        let (type_name, mut members) = extract(type_name, existing_type, root)?;
        let root = Root::parse(ctx, &type_name, &mut members, kind == Source::Existing)?;
        let metadata = Metadata::parse(ctx, &mut members)?;
        let meta = match node::take(&mut members, "_meta") {
            None | Some(Json::Null) => None,
            Some(Json::Obj(mut entries)) => {
                java_hash::order(&mut entries, java_hash::Built::Copy)?;
                Some(entries)
            }
            Some(_) => return Err(Failure::unsupported("a [_meta] that is not an object")),
        };
        if let Some((key, _)) = members.iter().find(|(k, _)| k.starts_with('_')) {
            return Err(Failure::unsupported(format_args!(
                "the root parameter [{key}], which a plugin's metadata field may own"
            )));
        }
        node::check_no_remaining(
            &members,
            "Root mapping definition has unsupported parameters: ",
        )?;
        let mapping = Self {
            root,
            metadata,
            meta,
            written: None,
        };
        validate::lookup(&mapping)?;
        Ok(mapping)
    }

    /// `Mapping.merge` of `incoming` into this mapping with
    /// `MAPPING_UPDATE`, and the names `MappingLookup` refuses; `settle`
    /// finishes what `MapperService.internalMerge` does.
    pub(crate) fn merge(&self, ctx: &IndexContext, incoming: &Mapping) -> Result<Mapping> {
        let merged = Mapping {
            root: self.root.merge(ctx, &incoming.root)?,
            metadata: self.metadata.merge(ctx, &incoming.metadata)?,
            meta: incoming.meta.clone().or_else(|| self.meta.clone()),
            written: None,
        };
        validate::lookup(&merged)?;
        Ok(merged)
    }

    /// The rest of `MapperService.internalMerge` for a parsed or merged
    /// mapping: `validateTypeName`, the source written, then
    /// `fixRedundantIncludes` and `DocumentMapper.validate` (with the
    /// limits unless Java already holds the mapping).
    pub(crate) fn settle(mut self, ctx: &IndexContext, kind: Source) -> Result<Mapping> {
        validate::type_name(&self.root.object.simple)?;
        self.written = Some(self.render(ctx));
        self.root.object.fix_redundant_includes(true);
        validate::document(ctx, &self, kind == Source::Update)?;
        Ok(self)
    }

    /// `DocumentMapper.mappingSource()`: `{"<type>":{...}}` as JSON, as
    /// written when settled.
    pub(crate) fn source(&self, ctx: &IndexContext) -> Cow<'_, str> {
        match &self.written {
            Some(text) => Cow::Borrowed(text),
            None => Cow::Owned(self.render(ctx)),
        }
    }

    /// `Mapping.toXContent` of the mapping as it stands.
    fn render(&self, ctx: &IndexContext) -> String {
        let mut out = Out::new();
        out.begin_object();
        self.root.write(ctx, &mut out, |out| {
            if let Some(meta) = &self.meta {
                out.key("_meta");
                out.json(&Json::Obj(meta.clone()));
            }
            self.metadata.write(ctx, out);
        });
        out.end_object();
        out.finish()
    }

    /// The mapping type.
    pub(crate) fn type_name(&self) -> &str {
        &self.root.object.simple
    }
}

/// `extractMapping`: the type and the members under it.
fn extract(
    type_name: &str,
    existing_type: Option<&str>,
    root: &Members,
) -> Result<(String, Members)> {
    let Some((first, value)) = root.first() else {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        return Ok((type_name.to_owned(), Vec::new()));
    };
    // `resolveDocumentType`: an update comes as `_doc`, which names the
    // existing mapping's type; a recovery has no existing type.
    let resolved = existing_type.unwrap_or(type_name);
    if first != type_name && first != resolved {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        return Ok((type_name.to_owned(), root.clone()));
    }
    match value {
        Json::Obj(members) => Ok((first.clone(), members.clone())),
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        Json::Null => Ok((first.clone(), Vec::new())),
        _ => Err(Failure::unsupported(format_args!(
            "a mapping [{first}] that is not an object"
        ))),
    }
}

#[cfg(test)]
#[path = "mapping_tests.rs"]
mod tests;
