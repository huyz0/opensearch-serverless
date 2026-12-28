//! The `phrase` suggestions of a search's shards made one answer, and that
//! answer written: `Suggestion.reduce`, `Entry.reduce` with
//! `PhraseSuggestion.Entry.merge` and `addOption`, `Option.mergeInto`,
//! `Suggestion.trim` and `Entry.toXContent`
//! (server/src/main/java/org/opensearch/search/suggest/Suggest.java and
//! phrase/PhraseSuggestion.java) at OpenSearch 3.10.0.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{self, Write};

use oss_rest::write_json_str;

use crate::response::write_java_float;
use crate::suggest_phrase::{PhraseEntry, PhraseOption, PhraseSuggestion};

/// `Suggestion.COMPARATOR`: the best score first, then the text by its
/// UTF-8 bytes.
fn order(a: &PhraseOption, b: &PhraseOption) -> Ordering {
    b.score
        .total_cmp(&a.score)
        .then_with(|| a.text.as_bytes().cmp(b.text.as_bytes()))
}

/// The entries of one suggestion over shards made one: options of one text
/// keep the best score, and only those above the greatest cut-off stay.
fn merge_entry(entries: Vec<PhraseEntry>) -> Result<PhraseEntry, String> {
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
        leader.cutoff = leader.cutoff.max(entry.cutoff);
        for option in entry.options {
            match at.get(&option.text) {
                Some(&i) => {
                    if let Some(kept) = leader.options.get_mut(i) {
                        kept.score = kept.score.max(option.score);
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
    let cutoff = leader.cutoff;
    leader.options.retain(|o| f64::from(o.score) > cutoff);
    leader.options.sort_by(order);
    Ok(leader)
}

/// The shards' answers made one; [`write_one`] cuts each entry to its
/// suggestion's `size`. One shard's answer is kept in its own order.
///
/// # Errors
///
/// Stock's message when the shards analysed a text differently.
pub fn reduce(shards: Vec<Vec<PhraseSuggestion>>) -> Result<Vec<PhraseSuggestion>, String> {
    let several = shards.len() > 1;
    let mut shards = shards.into_iter();
    let Some(mut leader) = shards.next() else {
        // ALLOC: empty; no shard answered.
        return Ok(Vec::new());
    };
    // ALLOC: one list a suggestion, bounded by the request body.
    let mut others: Vec<Vec<PhraseSuggestion>> = shards.collect();
    if !several {
        return Ok(leader);
    }
    for (at, suggestion) in leader.iter_mut().enumerate() {
        let size = suggestion.entries.len();
        // ALLOC: one list a term, bounded by the text.
        let mut column: Vec<PhraseEntry> = std::mem::take(&mut suggestion.entries);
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
            column.append(&mut theirs.entries);
        }
        // ALLOC: at most a few entries, bounded by the shards and words.
        suggestion.entries = vec![merge_entry(column)?];
    }
    Ok(leader)
}

/// One suggestion: its key (`phrase#name` with `typed_keys`) and its entry
/// with the first `size` options.
///
/// # Errors
///
/// A failed write.
pub fn write_one(
    out: &mut dyn Write,
    suggestion: &PhraseSuggestion,
    typed_keys: bool,
) -> io::Result<()> {
    if typed_keys {
        // ALLOC: one key a suggestion.
        write_json_str(out, &format!("phrase#{}", suggestion.name))?;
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
            if let Some(h) = &option.highlighted {
                out.write_all(b",\"highlighted\":")?;
                write_json_str(out, h)?;
            }
            out.write_all(b",\"score\":")?;
            write_java_float(out, option.score)?;
            out.write_all(b"}")?;
        }
        out.write_all(b"]}")?;
    }
    out.write_all(b"]")
}

#[cfg(test)]
#[path = "suggest_phrase_reduce_tests.rs"]
mod tests;
