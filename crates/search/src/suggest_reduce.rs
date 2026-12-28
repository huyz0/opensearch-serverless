//! The `term` suggestions of a search's shards made one answer, and that
//! answer written: `Suggest.reduce`, `Suggestion.reduce`, `Entry.reduce`
//! with `TermSuggestion.Entry.Option.mergeInto`, `Suggestion.trim` and
//! `Suggest.toXContent`
//! (server/src/main/java/org/opensearch/search/suggest/Suggest.java and
//! term/TermSuggestion.java) at OpenSearch 3.10.0.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{self, Write};

use oss_rest::write_json_str;

use crate::dsl::suggest::SortBy;
use crate::response::write_java_float;
use crate::suggest_phrase::PhraseSuggestion;
use crate::suggest_term::{TermEntry, TermOption, TermSuggestion};

/// `TermSuggestion.Score` and `Frequency`: the order of two options, the
/// first to write first.
fn order(sort: SortBy, a: &TermOption, b: &TermOption) -> Ordering {
    // `Float.compare` of the second against the first: the best score first.
    let by_score = || b.score.total_cmp(&a.score);
    let by_freq = || b.freq.cmp(&a.freq);
    // `Text.compareTo`: the UTF-8 bytes.
    let by_text = || a.text.as_bytes().cmp(b.text.as_bytes());
    match sort {
        SortBy::Score => by_score().then_with(by_freq).then_with(by_text),
        SortBy::Frequency => by_freq().then_with(by_score).then_with(by_text),
    }
}

/// The entries of one term over shards made one: an option of the same
/// text in several keeps the best score and the sum of the frequencies,
/// and the options are ordered as the suggestion sorts.
fn merge_entry(sort: SortBy, entries: Vec<TermEntry>) -> Result<TermEntry, String> {
    let mut entries = entries.into_iter();
    let Some(mut leader) = entries.next() else {
        // ALLOC: error path; one message.
        return Err("a suggestion entry without shards".to_owned());
    };
    // ALLOC: one slot an option of the leader, bounded by the shards' options.
    let mut at: HashMap<String, usize> = HashMap::new();
    for (i, o) in leader.options.iter().enumerate() {
        // ALLOC: one key an option.
        at.entry(o.text.clone()).or_insert(i);
    }
    for entry in entries {
        if entry.text != leader.text {
            // ALLOC: error path; one message.
            return Err(format!(
                "Can't merge suggest entries, this might be caused by suggest calls across \
                 multiple indices with different analysis chains. Suggest entries have \
                 different text actual [{}] expected [{}]",
                entry.text, leader.text
            ));
        }
        for option in entry.options {
            match at.get(&option.text) {
                Some(&i) => {
                    if let Some(kept) = leader.options.get_mut(i) {
                        kept.score = kept.score.max(option.score);
                        kept.freq = kept.freq.saturating_add(option.freq);
                    }
                }
                None => {
                    // ALLOC: one key an option.
                    at.insert(option.text.clone(), leader.options.len());
                    leader.options.push(option);
                }
            }
        }
    }
    leader.options.sort_by(|a, b| order(sort, a, b));
    Ok(leader)
}

/// The shards' answers made one; [`write()`] cuts each entry to its
/// suggestion's `size`. One shard's answer is kept in its own order, as
/// stock keeps a lone answer.
///
/// # Errors
///
/// Stock's message when the shards analysed a text differently.
pub fn reduce(shards: Vec<Vec<TermSuggestion>>) -> Result<Vec<TermSuggestion>, String> {
    let several = shards.len() > 1;
    let mut shards = shards.into_iter();
    let Some(mut leader) = shards.next() else {
        // ALLOC: empty; no shard answered.
        return Ok(Vec::new());
    };
    // ALLOC: one list a suggestion, bounded by the request body.
    let mut others: Vec<Vec<TermSuggestion>> = shards.collect();
    for (at, suggestion) in leader.iter_mut().enumerate() {
        if several {
            let size = suggestion.entries.len();
            let mut columns: Vec<Vec<TermEntry>> = std::mem::take(&mut suggestion.entries)
                .into_iter()
                // ALLOC: one list a term, bounded by the text.
                .map(|e| vec![e])
                .collect();
            for shard in &mut others {
                let Some(theirs) = shard.get_mut(at) else {
                    continue;
                };
                if theirs.entries.len() != size {
                    // ALLOC: error path; one message.
                    return Err(format!(
                        "Can't merge suggest result, this might be caused by suggest calls \
                         across multiple indices with different analysis chains. Suggest \
                         entries have different sizes actual [{}] expected [{size}]",
                        theirs.entries.len()
                    ));
                }
                for (column, entry) in columns.iter_mut().zip(theirs.entries.drain(..)) {
                    column.push(entry);
                }
            }
            suggestion.entries = columns
                .into_iter()
                .map(|c| merge_entry(suggestion.sort, c))
                // ALLOC: one entry a term, bounded by the text.
                .collect::<Result<_, _>>()?;
        }
    }
    Ok(leader)
}

/// `,"suggest":{...}`, nothing when there is no suggestion: each suggestion
/// under its name (`term#name` with `typed_keys`), in the order of their
/// names as `new Suggest(List)` sorts them, an object a term with its first
/// `size` options, as `Suggestion.trim` leaves them.
///
/// # Errors
///
/// A failed write.
pub fn write(
    out: &mut dyn Write,
    terms: &[TermSuggestion],
    phrases: &[PhraseSuggestion],
    typed_keys: bool,
) -> io::Result<()> {
    if terms.is_empty() && phrases.is_empty() {
        return Ok(());
    }
    out.write_all(b",\"suggest\":{")?;
    // ALLOC: one slot a suggestion, bounded by the request body.
    let mut named: Vec<(&str, Result<&TermSuggestion, &PhraseSuggestion>)> = terms
        .iter()
        .map(|t| (t.name.as_str(), Ok(t)))
        .chain(phrases.iter().map(|p| (p.name.as_str(), Err(p))))
        // ALLOC: bounded by the entries it is made from.
        .collect();
    // `String.compareTo`: UTF-16 units.
    named.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    for (i, (_, suggestion)) in named.into_iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        match suggestion {
            Ok(term) => write_term(out, term, typed_keys)?,
            Err(phrase) => crate::suggest_phrase_reduce::write_one(out, phrase, typed_keys)?,
        }
    }
    out.write_all(b"}")
}

/// One `term` suggestion under its key.
fn write_term(
    out: &mut dyn Write,
    suggestion: &TermSuggestion,
    typed_keys: bool,
) -> io::Result<()> {
    if typed_keys {
        // ALLOC: one key a suggestion.
        write_json_str(out, &format!("term#{}", suggestion.name))?;
    } else {
        write_json_str(out, &suggestion.name)?;
    }
    out.write_all(b":[")?;
    for (j, entry) in suggestion.entries.iter().enumerate() {
        if j > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"{\"text\":")?;
        write_json_str(out, &entry.text)?;
        write!(
            out,
            ",\"offset\":{},\"length\":{},\"options\":[",
            entry.offset, entry.length
        )?;
        for (k, option) in entry.options.iter().take(suggestion.size).enumerate() {
            if k > 0 {
                out.write_all(b",")?;
            }
            out.write_all(b"{\"text\":")?;
            write_json_str(out, &option.text)?;
            out.write_all(b",\"score\":")?;
            write_java_float(out, option.score)?;
            write!(out, ",\"freq\":{}}}", option.freq)?;
        }
        out.write_all(b"]}")?;
    }
    out.write_all(b"]")
}

#[cfg(test)]
#[path = "suggest_reduce_tests.rs"]
mod tests;
