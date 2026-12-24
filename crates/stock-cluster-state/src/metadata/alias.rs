//! Aliases and the compressed XContent mappings and filters travel as.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/AliasMetadata.java`
//! and `common/compress/CompressedXContent.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::wire::{read_byte_array, read_optional_bool, write_byte_array, write_optional_bool};

const WHAT: &str = "alias metadata";

/// `CompressedXContent` on the wire: the CRC32 of the uncompressed bytes,
/// then the compressed bytes, kept as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedXContent {
    /// CRC32 of the uncompressed XContent, as an int.
    pub crc32: i32,
    /// The compressed bytes (deflate with OpenSearch's header).
    pub bytes: Vec<u8>,
}

impl CompressedXContent {
    /// `readCompressedString`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            crc32: input.int("compressed xcontent")?,
            bytes: read_byte_array(input, "compressed xcontent")?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.int(self.crc32)?;
        write_byte_array(out, &self.bytes)
    }
}

/// `AliasMetadata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasMetadata {
    /// The alias name.
    pub alias: String,
    /// Its filter, compressed.
    pub filter: Option<CompressedXContent>,
    /// The routing for writes through it.
    pub index_routing: Option<String>,
    /// The routing for searches through it, comma-separated.
    pub search_routing: Option<String>,
    /// Whether it is the write index of its alias.
    pub write_index: Option<bool>,
    /// Whether it is hidden.
    pub is_hidden: Option<bool>,
}

impl AliasMetadata {
    /// `new AliasMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let alias = input.string(WHAT)?;
        let filter = if input.bool(WHAT)? {
            Some(CompressedXContent::read(input)?)
        } else {
            None
        };
        Ok(Self {
            alias,
            filter,
            index_routing: input.optional_string(WHAT)?,
            search_routing: input.optional_string(WHAT)?,
            write_index: read_optional_bool(input, WHAT)?,
            is_hidden: read_optional_bool(input, WHAT)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.alias)?;
        match &self.filter {
            None => out.bool(false)?,
            Some(filter) => {
                out.bool(true)?;
                filter.write(out)?;
            }
        }
        out.optional_string(self.index_routing.as_deref())?;
        out.optional_string(self.search_routing.as_deref())?;
        write_optional_bool(out, self.write_index)?;
        write_optional_bool(out, self.is_hidden)
    }
}
