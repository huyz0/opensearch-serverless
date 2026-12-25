//! The small parts every search phase message carries: the reader context
//! id, the original indices and their options, the rescore doc ids and the
//! bottom sort values.
//!
//! Ported from 3.10.0's `search/internal/ShardSearchContextId.java`,
//! `action/OriginalIndices.java`, `action/support/IndicesOptions.java`
//! (`readIndicesOptions`, `writeIndicesOptions`), `search/RescoreDocIds.java`
//! and `search/SearchSortValuesAndFormats.java`, all under
//! `server/src/main/java/org/opensearch/`.

use oss_transport::stream::{Input, Output};

use super::sort::{SortValue, read_sort_values, write_sort_values};
use super::wire::{preallocated, read_enum_set, write_enum_set};
use crate::{DocValueFormat, Error};

/// The id of a shard's reader context: what the fetch and free-context
/// phases name to reach the reader the query phase opened.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContextId {
    /// The session the id belongs to (a node's search service).
    pub session: String,
    /// The context's number inside the session.
    pub id: i64,
}

impl ContextId {
    /// `ShardSearchContextId(StreamInput)`: the number, then the session.
    ///
    /// # Errors
    ///
    /// A wire error for bytes that end early.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let id = input.long("a context id")?;
        let session = input.string("a context session")?;
        Ok(Self { session, id })
    }

    /// `ShardSearchContextId.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.long(self.id)?;
        out.string(&self.session)?;
        Ok(())
    }
}

/// `IndicesOptions`: two enum sets, kept as bits by ordinal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndicesOptions {
    /// `Option` ordinals: 0 ignore unavailable, 1 ignore aliases, 2 allow no
    /// indices, 3 forbid aliases to multiple indices, 4 forbid closed
    /// indices, 5 ignore throttled.
    pub options: u8,
    /// `WildcardStates` ordinals: 0 open, 1 closed, 2 hidden.
    pub expand_wildcards: u8,
}

impl IndicesOptions {
    /// `IndicesOptions.lenientExpandOpen()`: ignore unavailable, allow no
    /// indices, expand to open.
    pub const LENIENT_EXPAND_OPEN: Self = Self {
        options: 0b101,
        expand_wildcards: 0b1,
    };

    /// `readIndicesOptions`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an ordinal past the enum.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let options = read_enum_set(input, 6, "an indices option")?;
        let expand_wildcards = read_enum_set(input, 3, "a wildcard state")?;
        Ok(Self {
            options,
            expand_wildcards,
        })
    }

    /// `writeIndicesOptions`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_enum_set(out, self.options)?;
        write_enum_set(out, self.expand_wildcards)
    }
}

/// `OriginalIndices`: the index expressions the search named, and how they
/// resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalIndices {
    /// The expressions. Stock writes a null array as an empty one.
    pub indices: Vec<String>,
    /// The options.
    pub options: IndicesOptions,
}

impl OriginalIndices {
    /// `OriginalIndices.readOriginalIndices`.
    ///
    /// # Errors
    ///
    /// As [`IndicesOptions::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let indices = input.string_array("original indices")?;
        let options = IndicesOptions::read(input)?;
        Ok(Self { indices, options })
    }

    /// `OriginalIndices.writeOriginalIndices`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_strings(out, &self.indices)?;
        self.options.write(out)
    }
}

/// `writeStringArray` over owned strings.
pub(crate) fn write_strings(out: &mut Output<'_>, values: &[String]) -> Result<(), Error> {
    out.count(values.len())?;
    for value in values {
        out.string(value)?;
    }
    Ok(())
}

/// `RescoreDocIds`: for each rescorer, the doc ids it rescored, in the order
/// written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RescoreDocIds(pub Vec<(i32, Vec<i32>)>);

impl RescoreDocIds {
    /// `RescoreDocIds(StreamInput)`: a map of vint to a set of vints.
    ///
    /// # Errors
    ///
    /// A wire error for a count past the bytes left.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let count = input.count(2, "rescore doc ids")?;
        // ALLOC: up to `PREALLOC` items up front, then only as items decode.
        let mut entries = preallocated(count);
        for _ in 0..count {
            let key = input.vint("a rescorer index")?;
            let docs = input.count(1, "rescored doc ids")?;
            // ALLOC: up to `PREALLOC` items up front, then only as items decode.
            let mut ids = preallocated(docs);
            for _ in 0..docs {
                ids.push(input.vint("a rescored doc id")?);
            }
            entries.push((key, ids));
        }
        Ok(Self(entries))
    }

    /// `RescoreDocIds.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.count(self.0.len())?;
        for (key, ids) in &self.0 {
            out.vint(*key)?;
            out.count(ids.len())?;
            for id in ids {
                out.vint(*id)?;
            }
        }
        Ok(())
    }
}

/// `SearchSortValuesAndFormats`: the sort values of the worst hit a
/// coordinator kept, which lets a shard skip what cannot compete.
#[derive(Debug, Clone, PartialEq)]
pub struct SortValuesAndFormats {
    /// The raw values.
    pub raw: Vec<SortValue>,
    /// The values as their formats print them.
    pub formatted: Vec<SortValue>,
    /// One format a formatted value.
    pub formats: Vec<DocValueFormat>,
}

impl SortValuesAndFormats {
    /// `SearchSortValuesAndFormats(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`SortValue::read`] and [`DocValueFormat::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let raw = read_sort_values(input)?;
        let formatted = read_sort_values(input)?;
        // ALLOC: up to `PREALLOC` items up front, then only as items decode.
        let mut formats = preallocated(formatted.len());
        for _ in 0..formatted.len() {
            formats.push(DocValueFormat::read(input)?);
        }
        Ok(Self {
            raw,
            formatted,
            formats,
        })
    }

    /// `SearchSortValuesAndFormats.writeTo`.
    ///
    /// # Errors
    ///
    /// A format count other than the formatted values', which stock's
    /// reader could not read back, is malformed.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        if self.formats.len() != self.formatted.len() {
            return Err(Error::malformed(
                "sort values and formats",
                "one format a formatted value",
            ));
        }
        write_sort_values(out, &self.raw)?;
        write_sort_values(out, &self.formatted)?;
        for format in &self.formats {
            format.write(out)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices_options_refuse_an_ordinal_past_the_enum() {
        // One option, ordinal 6.
        assert_eq!(
            IndicesOptions::read(&mut Input::new(&[1, 6])).unwrap_err(),
            Error::unsupported("an indices option", "6")
        );
        let mut buf = Vec::new();
        IndicesOptions::LENIENT_EXPAND_OPEN
            .write(&mut Output::new(&mut buf, 64))
            .unwrap();
        assert_eq!(buf, [2, 0, 2, 1, 0]);
    }

    #[test]
    fn formats_must_match_the_formatted_values() {
        let values = SortValuesAndFormats {
            raw: vec![SortValue::Long(1)],
            formatted: vec![SortValue::Long(1)],
            formats: Vec::new(),
        };
        let mut buf = Vec::new();
        assert!(values.write(&mut Output::new(&mut buf, 64)).is_err());
    }
}
