//! The body of a search's response: `took`, `_shards`, the hits and the
//! aggregations, then the suggestions.

use std::io::Write;

use oss_doc::mapping::json::write_str;
use oss_reader::aggs::metric::render::write_aggregations_piped;
use oss_reader::aggs::partial::Partial;
use oss_reader::response::write_java_float;

use super::{Params, Shards};
use crate::reduce::hits::Relation;

/// What is written after the hits: the aggregations' partials, the top
/// hits' bodies by name, and the suggestions.
pub(super) type Tail<'a> = (
    &'a [Partial],
    &'a [(String, Vec<u8>)],
    &'a [oss_reader::suggest_term::TermSuggestion],
    &'a [oss_reader::suggest_phrase::PhraseSuggestion],
);

/// Writes the response body.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_envelope<T: Shards>(
    out: &mut Vec<u8>,
    p: &Params,
    merged: &crate::reduce::hits::Merged<(usize, usize)>,
    rendered: &[Vec<u8>],
    failures: &[(usize, String)],
    (shards, answered): (usize, usize),
    timed_out: bool,
    t: &T,
    (parts, top_bodies, suggest, phrase): Tail<'_>,
) -> std::io::Result<()> {
    write!(out, "{{\"took\":{},\"timed_out\":{timed_out}", p.took_ms)?;
    if let Some(early) = merged.terminated_early {
        write!(out, ",\"terminated_early\":{early}")?;
    }
    write!(
        out,
        ",\"_shards\":{{\"total\":{},\"successful\":{},\"skipped\":{},\"failed\":{}",
        shards.saturating_add(p.skipped),
        answered.saturating_add(p.skipped),
        p.skipped,
        failures.len()
    )?;
    if !failures.is_empty() {
        out.write_all(b",\"failures\":[")?;
        for (i, (shard, reason)) in failures.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            // ALLOC: one escaped string a failed shard.
            let mut text = String::new();
            write_str(&mut text, t.index(*shard));
            let mut why = String::new();
            write_str(&mut why, reason);
            write!(
                out,
                "{{\"shard\":{shard},\"index\":{text},\"reason\":{{\"type\":\"exception\",\"reason\":{why}}}}}"
            )?;
        }
        out.write_all(b"]")?;
    }
    out.write_all(b"},\"hits\":{")?;
    if p.show_total && p.total_as_int {
        write!(out, "\"total\":{},", merged.total)?;
    } else if p.show_total {
        let relation = match merged.relation {
            Relation::Equal => "eq",
            Relation::AtLeast => "gte",
        };
        write!(
            out,
            "\"total\":{{\"value\":{},\"relation\":\"{relation}\"}},",
            merged.total
        )?;
    }
    out.write_all(b"\"max_score\":")?;
    match merged.max_score {
        Some(score) => write_java_float(out, score)?,
        None => out.write_all(b"null")?,
    }
    out.write_all(b",\"hits\":[")?;
    for (i, hit) in rendered.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        out.write_all(hit)?;
    }
    out.write_all(b"]}")?;
    oss_reader::aggs::metric::meta::scoped(&p.metas, || {
        write_aggregations_piped(
            out,
            parts,
            &p.pipelines,
            p.typed_keys,
            &mut |out, name, _| match top_bodies.iter().find(|(n, _)| n == name) {
                Some((_, body)) => out.write_all(body),
                None => Ok(()),
            },
        )
    })?;
    oss_reader::suggest_reduce::write(out, suggest, phrase, p.typed_keys)?;
    out.write_all(b"}")
}
