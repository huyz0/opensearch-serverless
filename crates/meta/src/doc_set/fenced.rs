//! A change fenced on the document it read: it lands only over the very
//! bytes the caller saw.

use super::{ATTEMPTS, DocSet, Read, Swapped, Unnamed, validate_doc_name};
use crate::error::MetaError;
use crate::pit::new_id;

/// Names one version of a document: the content key its marker entry held
/// when it was read. Every write of a document uses a new key, so the same
/// token later means the document has not been written since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token(String);

impl DocSet {
    /// As [`DocSet::get`], also naming the version read.
    ///
    /// # Errors
    ///
    /// As [`DocSet::get`].
    pub fn get_versioned(
        &self,
        name: &str,
        marker_buf: &mut [u8],
        body_buf: &mut [u8],
    ) -> Result<Option<(usize, Token)>, MetaError> {
        validate_doc_name(name, self.kind)?;
        for _ in 0..2 {
            let read = self.read(marker_buf)?;
            let Some(content) = read.marker.content(name) else {
                return Ok(None);
            };
            if let Some(len) = self.read_content(content, body_buf)? {
                // ALLOC: one content key, a few dozen bytes, once a read.
                return Ok(Some((len, Token(content.to_owned()))));
            }
        }
        // ALLOC: one name, once, on a damaged set
        Err(MetaError::MissingContent(name.to_owned()))
    }

    /// Replaces the document `name` with `source` only while it is still the
    /// version `read` names; `false` (and nothing written) when it has been
    /// written, or removed, since. A swap lost to a change of another
    /// document of the set is retried against the fresh marker, up to 10
    /// attempts. Costs what [`DocSet::put`] costs: the marker read, the
    /// bytes, the marker swap.
    ///
    /// # Errors
    ///
    /// As [`DocSet::put`].
    pub fn put_if_unchanged(
        &self,
        name: &str,
        source: &[u8],
        read: &Token,
        marker_buf: &mut [u8],
    ) -> Result<bool, MetaError> {
        validate_doc_name(name, self.kind)?;
        if source.len() > self.kind.max_doc_bytes() {
            return Err(MetaError::InvalidArgument(
                "a document is over its size bound",
            ));
        }
        let mut written = Unnamed::default();
        for _ in 0..ATTEMPTS {
            let Read {
                mut marker,
                generation,
            } = self
                .read(marker_buf)
                .inspect_err(|_| self.settle(&mut written))?;
            if written.landed(marker.content(name)) {
                return Ok(true);
            }
            let previous = marker.content(name).map(str::to_owned);
            if previous.as_deref() != Some(read.0.as_str()) {
                self.drop_unless_named(&mut written, &marker);
                return Ok(false);
            }
            let fresh = match written.id() {
                // ALLOC: one content id, a few dozen bytes, once an attempt.
                Some(id) => id.to_owned(),
                None => {
                    let id = new_id()?;
                    self.write_content(&id, source)?;
                    written.set(id.clone());
                    id
                }
            };
            marker.insert(name, &fresh);
            marker.version = marker.version.saturating_add(1);
            let swapped = self.swap_outcome(&marker, generation);
            written.sent(&swapped);
            // An `Err` may have applied: settle reads before deleting.
            let swapped = swapped.inspect_err(|_| self.settle(&mut written))?;
            if swapped == Swapped::Applied {
                if let Some(old) = previous
                    && !marker.shares(&old)
                {
                    self.drop_content(&old);
                }
                return Ok(true);
            }
        }
        self.settle(&mut written);
        Err(MetaError::Contended)
    }
}
