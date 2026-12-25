//! Writing a `ForwardedSearchRequest`: the bytes the Java shell writes for
//! the same request, for the part of the source this node reads and a
//! match-all or absent query, and the hit-shaping parts.

use super::hit_options::HitOptions;
use super::query::{Node, Query, Value};
use super::{Refusal, Request, Source};
use crate::stream::Output;

impl Request {
    /// The request's wire bytes, in the layout [`Request::read`] reads.
    ///
    /// # Errors
    ///
    /// [`Refusal::UnsupportedQuery`] for a query other than match-all, which
    /// this writer does not encode, or the wire's own error for a value that
    /// does not fit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Refusal> {
        self.parent.write(out)?;
        out.string(&self.index)?;
        out.vint(self.shard)?;
        self.source.write(out)?;
        out.optional_string(self.index_uuid.as_deref())?;
        out.long(self.now_millis)?;
        Ok(())
    }
}

fn float(out: &mut Output<'_>, value: f32) -> Result<(), Refusal> {
    out.bytes(&value.to_bits().to_be_bytes())?;
    Ok(())
}

/// One query builder as `writeNamedWriteable` writes it: match-all only.
pub(super) fn query(out: &mut Output<'_>, node: &Node) -> Result<(), Refusal> {
    if !matches!(node.query, Query::MatchAll) || node.name.is_some() {
        return Err(Refusal::UnsupportedQuery(
            "a query other than match_all".into(),
        ));
    }
    out.string("match_all")?;
    float(out, node.boost)?;
    out.optional_string(None)?;
    Ok(())
}

/// `writeGenericValue` for the kinds [`super::query::value`] reads; a
/// string is written as a string (tag 0), never as a `BytesRef`.
pub(super) fn value(out: &mut Output<'_>, value: &Value) -> Result<(), Refusal> {
    match value {
        Value::Null => out.byte(0xFF)?,
        Value::Str(text) => {
            out.byte(0)?;
            out.string(text)?;
        }
        Value::Int(number) => {
            out.byte(1)?;
            out.int(*number)?;
        }
        Value::Long(number) => {
            out.byte(2)?;
            out.long(*number)?;
        }
        Value::Float(number) => {
            out.byte(3)?;
            float(out, *number)?;
        }
        Value::Double(number) => {
            out.byte(4)?;
            out.bytes(&number.to_bits().to_be_bytes())?;
        }
        Value::Bool(flag) => {
            out.byte(5)?;
            out.bool(*flag)?;
        }
    }
    Ok(())
}

impl Source {
    /// The source's wire bytes: `SearchSourceBuilder.writeTo` with every
    /// field this node does not run at its default.
    ///
    /// # Errors
    ///
    /// As [`Request::write`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Refusal> {
        self.write_with(&HitOptions::default(), out)
    }

    /// As [`Self::write`], with the hit-shaping parts in `options`.
    ///
    /// # Errors
    ///
    /// As [`Request::write`], and for a highlight query other than
    /// match-all.
    pub fn write_with(&self, options: &HitOptions, out: &mut Output<'_>) -> Result<(), Refusal> {
        if self.aggregations.is_empty() && self.pipelines.is_empty() {
            out.bool(false)?;
        } else {
            out.bool(true)?;
            super::aggs::write_with_pipelines(&self.aggregations, &self.pipelines, out)?;
        }
        out.byte(2)?; // explain: none
        match &self.fetch_source {
            Some((fetch, includes, excludes)) => {
                out.bool(true)?;
                out.bool(*fetch)?;
                out.string_array(&includes.iter().map(String::as_str).collect::<Vec<_>>())?;
                out.string_array(&excludes.iter().map(String::as_str).collect::<Vec<_>>())?;
            }
            None => out.bool(false)?,
        }
        options.write_docvalue_fields(out)?;
        options.write_stored_fields(out)?;
        out.vint(self.from)?;
        options.write_highlight(out)?;
        out.vint(0)?; // indices_boost
        match self.min_score {
            Some(score) => {
                out.bool(true)?;
                float(out, score)?;
            }
            None => out.bool(false)?,
        }
        out.bool(false)?; // post_filter
        match &self.query {
            None => out.bool(false)?,
            Some(node) => {
                out.bool(true)?;
                query(out, node)?;
            }
        }
        out.bool(false)?; // rescore
        out.bool(false)?; // script_fields
        out.vint(self.size)?;
        options.write_sort(out)?;
        out.bool(false)?; // stats
        out.bool(false)?; // suggest
        out.vint(self.terminate_after)?;
        match self.timeout_millis {
            Some(millis) => {
                out.bool(true)?;
                // The largest `TimeUnit` that holds the count exactly; the
                // request does not keep the unit it was written in.
                let (count, unit) = [
                    (86_400_000_i64, 6_u8),
                    (3_600_000, 5),
                    (60_000, 4),
                    (1_000, 3),
                ]
                .into_iter()
                .find(|(per, _)| millis != 0 && millis.checked_rem(*per) == Some(0))
                .map_or((millis, 2), |(per, unit)| {
                    (millis.checked_div(per).unwrap_or(millis), unit)
                });
                out.zlong(count)?;
                out.byte(unit)?;
            }
            None => out.bool(false)?,
        }
        out.bool(false)?; // track_scores
        out.byte(2)?; // version: none
        out.byte(2)?; // seq_no_primary_term: none
        out.vint(0)?; // ext
        out.bool(false)?; // profile
        out.bool(false)?; // search_after
        out.bool(false)?; // slice
        out.bool(false)?; // collapse
        match self.track_total_hits_up_to {
            Some(up_to) => {
                out.bool(true)?;
                out.int(up_to)?;
            }
            None => out.bool(false)?,
        }
        out.bool(false)?; // fields
        out.bool(false)?; // pit
        out.bool(false)?; // search_pipeline source
        out.byte(2)?; // include_named_queries_score: none
        out.bool(false)?; // derived fields object
        out.bool(false)?; // derived fields
        out.bool(false)?; // search_pipeline
        out.bool(false)?; // verbose_pipeline
        Ok(())
    }
}
