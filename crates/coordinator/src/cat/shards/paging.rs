//! Bounded shard listing parameters and its continuation cursor.

use super::super::token;

/// Default and minimum number of logical shards in a listing page.
pub const MIN_SHARDS: usize = 2_000;
/// Maximum number of logical shards in a listing page.
pub const MAX_SHARDS: usize = 20_000;

/// The decoded last shard from which a listing resumes.
#[derive(Debug, PartialEq, Eq)]
pub struct ShardCursor {
    /// The index's name at the page boundary.
    pub index: String,
    /// Its creation timestamp, or zero for an older record.
    pub created_at: i64,
    /// The last shard displayed for that index.
    pub shard: u32,
}

/// The parameters that affect selection of a shard page.
pub struct ShardPage {
    /// The maximum number of rows in this page.
    pub size: usize,
    /// True for the descending creation order of explicit targets.
    pub descending: bool,
    /// The last displayed index and shard.
    pub after: Option<ShardCursor>,
}

/// An invalid list query parameter.
pub enum ShardPageError {
    /// A size or sort value stock rejects.
    IllegalArgument(String),
    /// A size token that is outside Java's integer syntax or range.
    InvalidInteger(String),
    /// A next token that cannot identify a listing position.
    InvalidToken,
}

impl ShardPage {
    /// Validates and decodes a shard listing request.
    ///
    /// # Errors
    ///
    /// An invalid size, sort or continuation token.
    pub fn parse(
        size: Option<&str>,
        sort: Option<&str>,
        next: Option<&str>,
    ) -> Result<Self, ShardPageError> {
        let size = match size {
            Some(raw) => raw.parse::<i32>().map_err(|_| {
                // ALLOC: error path; one bounded query parameter.
                ShardPageError::InvalidInteger(raw.to_owned())
            })?,
            None => 2_000,
        };
        let size = usize::try_from(size)
            .ok()
            .filter(|&size| size > 0)
            .ok_or_else(|| {
                // ALLOC: error path; one fixed message.
                ShardPageError::IllegalArgument("size must be greater than zero".to_owned())
            })?;
        let descending = match sort {
            None | Some("asc") => false,
            Some("desc") => true,
            Some(_) => {
                // ALLOC: error path; one fixed message.
                return Err(ShardPageError::IllegalArgument(
                    "value of sort can either be asc or desc".to_owned(),
                ));
            }
        };
        if size < MIN_SHARDS {
            // ALLOC: error path; one fixed message.
            return Err(ShardPageError::IllegalArgument(format!(
                "size should at least be [{MIN_SHARDS}]"
            )));
        }
        if size > MAX_SHARDS {
            // ALLOC: error path; one fixed message.
            return Err(ShardPageError::IllegalArgument(format!(
                "size should be less than [{MAX_SHARDS}]"
            )));
        }
        let after = next
            .map(|next| ShardCursor::parse(next).ok_or(ShardPageError::InvalidToken))
            .transpose()?;
        Ok(Self {
            size,
            descending,
            after,
        })
    }
}

/// Encodes a last-emitted shard for the next page.
#[must_use]
pub fn shard_token(index: &str, created_at: i64, shard: u32) -> String {
    // ALLOC: the index name and two integral values, bounded by the descriptor.
    let position = format!("{shard}|{created_at}|{index}");
    token::encode(position.as_bytes())
}

impl ShardCursor {
    fn parse(text: &str) -> Option<Self> {
        let raw = token::decode(text)?;
        let position = std::str::from_utf8(&raw).ok()?;
        let mut parts = position.splitn(3, '|');
        let shard: u32 = parts.next()?.parse().ok()?;
        let created_at: i64 = parts.next()?.parse().ok()?;
        let index = parts.next()?;
        if shard > i32::MAX.cast_unsigned()
            || created_at < 0
            || index.is_empty()
            || parts.next().is_some()
        {
            return None;
        }
        Some(Self {
            // ALLOC: one index name bounded by the input token length.
            index: index.to_owned(),
            created_at,
            shard,
        })
    }
}
