//! Writing the hit-shaping parts in the layout [`super`] reads.

use super::super::{Refusal, write};
use super::{
    BoundaryScanner, HighlightOptions, HighlightOrder, HitOptions, Sort, SortMode, SortOrder,
};
use crate::stream::Output;

fn strings(out: &mut Output<'_>, values: &[String]) -> Result<(), Refusal> {
    // ALLOC: one reference a string, at most the 1,024 items a source holds.
    out.string_array(&values.iter().map(String::as_str).collect::<Vec<_>>())?;
    Ok(())
}

fn write_optional_strings(
    out: &mut Output<'_>,
    values: Option<&Vec<String>>,
) -> Result<(), Refusal> {
    match values {
        Some(values) => {
            out.bool(true)?;
            strings(out, values)
        }
        None => Ok(out.bool(false)?),
    }
}

fn write_optional_vint(out: &mut Output<'_>, value: Option<i32>) -> Result<(), Refusal> {
    match value {
        Some(value) => {
            out.bool(true)?;
            Ok(out.vint(value)?)
        }
        None => Ok(out.bool(false)?),
    }
}

fn write_optional_bool(out: &mut Output<'_>, value: Option<bool>) -> Result<(), Refusal> {
    Ok(out.byte(value.map_or(2, u8::from))?)
}

fn write_optional_ordinal(out: &mut Output<'_>, ordinal: Option<u8>) -> Result<(), Refusal> {
    write_optional_vint(out, ordinal.map(i32::from))
}

const fn order_ordinal(order: SortOrder) -> u8 {
    match order {
        SortOrder::Asc => 0,
        SortOrder::Desc => 1,
    }
}

pub(super) const fn mode_ordinal(mode: SortMode) -> u8 {
    match mode {
        SortMode::Min => 0,
        SortMode::Max => 1,
        SortMode::Sum => 2,
        SortMode::Avg => 3,
        SortMode::Median => 4,
    }
}

pub(super) const fn scanner_ordinal(scanner: BoundaryScanner) -> u8 {
    match scanner {
        BoundaryScanner::Chars => 0,
        BoundaryScanner::Word => 1,
        BoundaryScanner::Sentence => 2,
    }
}

impl HitOptions {
    /// `docvalue_fields` as `SearchSourceBuilder.writeTo` writes it.
    pub(in crate::actions::search_shard) fn write_docvalue_fields(
        &self,
        out: &mut Output<'_>,
    ) -> Result<(), Refusal> {
        let Some(fields) = &self.docvalue_fields else {
            return Ok(out.bool(false)?);
        };
        out.bool(true)?;
        out.count(fields.len())?;
        for field in fields {
            out.string(&field.field)?;
            out.optional_string(field.format.as_deref())?;
        }
        Ok(())
    }

    /// `stored_fields`: `writeOptionalWriteable(StoredFieldsContext)`.
    pub(in crate::actions::search_shard) fn write_stored_fields(
        &self,
        out: &mut Output<'_>,
    ) -> Result<(), Refusal> {
        let Some(stored) = &self.stored_fields else {
            return Ok(out.bool(false)?);
        };
        out.bool(true)?;
        let Some(fields) = &stored.fields else {
            return Ok(out.bool(false)?);
        };
        out.bool(true)?;
        out.byte(7)?;
        out.count(fields.len())?;
        for field in fields {
            out.byte(0)?;
            out.string(field)?;
        }
        Ok(())
    }

    /// `highlight`: `writeOptionalWriteable(HighlightBuilder)`.
    pub(in crate::actions::search_shard) fn write_highlight(
        &self,
        out: &mut Output<'_>,
    ) -> Result<(), Refusal> {
        let Some(highlight) = &self.highlight else {
            return Ok(out.bool(false)?);
        };
        out.bool(true)?;
        write_options(out, &highlight.options)?;
        out.optional_string(highlight.encoder.as_deref())?;
        out.bool(highlight.explicit_field_order)?;
        out.count(highlight.fields.len())?;
        for field in &highlight.fields {
            write_options(out, &field.options)?;
            out.string(&field.name)?;
            out.vint(field.fragment_offset)?;
            write_optional_strings(out, field.matched_fields.as_ref())?;
        }
        Ok(())
    }

    /// `sort`: a present flag, a count, then each named sort builder.
    pub(in crate::actions::search_shard) fn write_sort(
        &self,
        out: &mut Output<'_>,
    ) -> Result<(), Refusal> {
        let Some(sorts) = &self.sort else {
            return Ok(out.bool(false)?);
        };
        out.bool(true)?;
        out.count(sorts.len())?;
        for sort in sorts {
            match sort {
                Sort::Score(order) => {
                    out.string("_score")?;
                    out.vint(i32::from(order_ordinal(*order)))?;
                }
                Sort::Field(sort) => {
                    out.string("field_sort")?;
                    out.string(&sort.field)?;
                    out.bool(false)?; // nested_filter
                    out.bool(false)?; // nested_path
                    write::value(out, &sort.missing)?;
                    write_optional_ordinal(out, sort.order.map(order_ordinal))?;
                    write_optional_ordinal(out, sort.mode.map(mode_ordinal))?;
                    out.optional_string(sort.unmapped_type.as_deref())?;
                    out.bool(false)?; // nested
                    out.optional_string(sort.numeric_type.as_deref())?;
                }
            }
        }
        Ok(())
    }
}

fn write_options(out: &mut Output<'_>, options: &HighlightOptions) -> Result<(), Refusal> {
    write_optional_strings(out, options.pre_tags.as_ref())?;
    write_optional_strings(out, options.post_tags.as_ref())?;
    write_optional_vint(out, options.fragment_size)?;
    write_optional_vint(out, options.number_of_fragments)?;
    out.optional_string(options.highlighter_type.as_deref())?;
    out.optional_string(options.fragmenter.as_deref())?;
    match &options.query {
        Some(node) => {
            out.bool(true)?;
            write::query(out, node)?;
        }
        None => out.bool(false)?,
    }
    write_optional_ordinal(
        out,
        options.order.map(|order| match order {
            HighlightOrder::None => 0,
            HighlightOrder::Score => 1,
        }),
    )?;
    write_optional_bool(out, options.highlight_filter)?;
    write_optional_bool(out, options.force_source)?;
    write_optional_ordinal(out, options.boundary_scanner.map(scanner_ordinal))?;
    write_optional_vint(out, options.boundary_max_scan)?;
    out.optional_string(options.boundary_chars.as_deref())?;
    out.optional_string(options.boundary_scanner_locale.as_deref())?;
    write_optional_vint(out, options.no_match_size)?;
    write_optional_vint(out, options.phrase_limit)?;
    out.bool(false)?; // options
    write_optional_bool(out, options.require_field_match)?;
    write_optional_vint(out, options.max_analyzer_offset)
}
