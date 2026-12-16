//! A document put. A marker swap whose answer was lost may have applied:
//! the bytes it named are deleted only after a marker read shows them
//! unnamed, and a put that finds its own swap landed is done.

use super::{ATTEMPTS, DocSet, Put, Read, Swapped, Unnamed, validate_doc_name};
use crate::error::MetaError;
use crate::pit::new_id;

impl DocSet {
    /// Stores `source` as `name`, replacing a document of that name unless
    /// `require_absent`. The bytes first under a new key, then one swap of
    /// the marker naming them; the replaced bytes go afterwards unless
    /// another name reads them. A lost swap reads the marker and tries again,
    /// up to 10 attempts, writing the bytes once.
    ///
    /// # Errors
    ///
    /// [`MetaError::InvalidDocName`]; [`MetaError::InvalidArgument`] for a
    /// document over its kind's [`oss_format::DocKind::max_doc_bytes`]; [`MetaError::AlreadyExists`] under
    /// `require_absent`; [`MetaError::TooManyDocs`] for a new name in a full
    /// set; [`MetaError::Contended`]; [`MetaError::Format`];
    /// [`MetaError::Blob`].
    pub fn put(
        &self,
        name: &str,
        source: &[u8],
        require_absent: bool,
        marker_buf: &mut [u8],
    ) -> Result<(), MetaError> {
        self.put_counted(name, source, require_absent, marker_buf)
            .map(|_| ())
    }

    /// As [`DocSet::put_counted`], for a set that holds at most `cap` names.
    ///
    /// # Errors
    ///
    /// As [`DocSet::put_counted`].
    pub fn put_capped(
        &self,
        name: &str,
        source: &[u8],
        require_absent: bool,
        cap: usize,
        marker_buf: &mut [u8],
    ) -> Result<Put, MetaError> {
        self.put_inner(name, source, require_absent, cap, marker_buf)
    }

    /// As [`DocSet::put`], telling the change count after it and whether it
    /// replaced a document.
    ///
    /// # Errors
    ///
    /// As [`DocSet::put`], and [`MetaError::NoSuchSet`] for a set made by
    /// [`DocSet::new_created`] that was never created.
    pub fn put_counted(
        &self,
        name: &str,
        source: &[u8],
        require_absent: bool,
        marker_buf: &mut [u8],
    ) -> Result<Put, MetaError> {
        self.put_inner(
            name,
            source,
            require_absent,
            self.kind.max_docs(),
            marker_buf,
        )
    }

    fn put_inner(
        &self,
        name: &str,
        source: &[u8],
        require_absent: bool,
        cap: usize,
        marker_buf: &mut [u8],
    ) -> Result<Put, MetaError> {
        validate_doc_name(name, self.kind)?;
        if source.len() > self.kind.max_doc_bytes() {
            return Err(MetaError::InvalidArgument(
                "a document is over its size bound",
            ));
        }
        let mut written = Unnamed::default();
        // Whether the swap last sent replaced a document.
        let mut sent_replaced = false;
        for _ in 0..ATTEMPTS {
            let Read {
                mut marker,
                generation,
            } = self
                .read(marker_buf)
                .inspect_err(|_| self.settle(&mut written))?;
            if written.landed(marker.content(name)) {
                return Ok(Put {
                    version: marker.version,
                    replaced: sent_replaced,
                });
            }
            let exists = marker.content(name).is_some();
            let refusal = if require_absent && exists {
                Some(MetaError::AlreadyExists)
            } else if !exists && marker.entries.len() >= cap {
                Some(MetaError::TooManyDocs)
            } else {
                None
            };
            if let Some(refusal) = refusal {
                self.drop_unless_named(&mut written, &marker);
                return Err(refusal);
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
            let previous = marker.content(name).map(str::to_owned);
            let replaced = previous.is_some();
            sent_replaced = replaced;
            marker.insert(name, &fresh);
            marker.version = marker.version.saturating_add(1);
            let swapped = self.swap_outcome(&marker, generation);
            written.sent(&swapped);
            // An `Err` may have applied: settle reads before deleting.
            let swapped = swapped.inspect_err(|_| self.settle(&mut written))?;
            if swapped == Swapped::Applied {
                if let Some(old) = previous
                    && old != fresh
                    && !marker.shares(&old)
                {
                    self.drop_content(&old);
                }
                return Ok(Put {
                    version: marker.version,
                    replaced,
                });
            }
        }
        self.settle(&mut written);
        Err(MetaError::Contended)
    }
}
