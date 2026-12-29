//! `GET /_serverless/migrations`: an administrator's page through the
//! migration registry, by cursor. A page reads bucket pages only, one GET
//! each and at most [`MAX_PAGES_A_CALL`] a call, never a LIST and never a
//! run's record, and counts the entries it returns by state; summing those
//! counts over a whole walk gives the cluster's totals, approximately: an
//! entry added to a page the walk already passed is not counted.

use oss_rest::{JSON, Request, Response, RestError};

use crate::writer::migrate::bucket::{self, State};

use super::{MigrationService, unavailable};

/// The query parameters the listing takes.
pub(super) const PARAMS: &[&str] = &["cursor", "size"];

/// The entries a call returns when it names no `size`.
const DEFAULT_SIZE: usize = 100;

/// The most entries a call returns.
const MAX_SIZE: usize = 1_000;

/// The most bucket pages a call reads.
pub(super) const MAX_PAGES_A_CALL: u32 = 16;

/// Where a walk is: a bucket and a page of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cursor {
    bucket: u32,
    page: u32,
}

impl Cursor {
    fn parse(text: &str) -> Option<Self> {
        let (bucket, page) = text.split_once('-')?;
        Some(Self {
            bucket: bucket.parse().ok()?,
            page: page.parse().ok()?,
        })
    }

    fn write(self, out: &mut String) {
        use std::fmt::Write as _;
        let _ = write!(out, "\"{}-{}\"", self.bucket, self.page);
    }
}

impl MigrationService {
    pub(super) fn page(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let mut at = match req.param("cursor") {
            None => Cursor { bucket: 0, page: 0 },
            Some(text) => Cursor::parse(&text).ok_or_else(|| {
                RestError::illegal_argument(format!("[cursor] [{text}] is not a cursor"))
            })?,
        };
        let size = match req.param("size") {
            None => DEFAULT_SIZE,
            Some(text) => text
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=MAX_SIZE).contains(n))
                .ok_or_else(|| {
                    RestError::illegal_argument(format!(
                        "[size] [{text}] is not a number from 1 to {MAX_SIZE}"
                    ))
                })?,
        };
        let count = self.bucket_count()?;
        if at.bucket >= count || at.page >= bucket::MAX_PAGES {
            return Err(RestError::illegal_argument(format!(
                "[cursor] names page {} of bucket {}, of {count} buckets",
                at.page, at.bucket
            )));
        }
        // ALLOC: the response, at most MAX_PAGES_A_CALL whole pages of
        // MAX_PAGE_BYTES read, about 512 KiB.
        let mut out = String::with_capacity(256);
        out.push_str("{\"migrations\":[");
        let (mut returned, mut active, mut ended) = (0usize, 0u64, 0u64);
        let mut read: u32 = 0;
        let mut next = Some(at);
        while let Some(cursor) = next {
            if read >= MAX_PAGES_A_CALL || returned >= size {
                break;
            }
            at = cursor;
            read = read.saturating_add(1);
            let page = bucket::read_page(
                &*self.store,
                &crate::writer::migrate::bucket::migrations(&self.base),
                at.bucket,
                at.page,
            )
            .map_err(unavailable)?;
            let more = page.as_ref().is_some_and(|(p, _)| p.more);
            for entry in page.iter().flat_map(|(p, _)| &p.entries) {
                if returned > 0 {
                    out.push(',');
                }
                entry.write_json(&mut out);
                returned = returned.saturating_add(1);
                match entry.state {
                    State::Active => active = active.saturating_add(1),
                    State::Final => ended = ended.saturating_add(1),
                }
            }
            next = if more {
                Some(Cursor {
                    bucket: at.bucket,
                    page: at.page.saturating_add(1),
                })
            } else {
                (at.bucket.saturating_add(1) < count).then_some(Cursor {
                    bucket: at.bucket.saturating_add(1),
                    page: 0,
                })
            };
        }
        // A page is read whole: a walk may return a little past `size`.
        out.push_str("],\"counts\":{\"active\":");
        out.push_str(&active.to_string());
        out.push_str(",\"final\":");
        out.push_str(&ended.to_string());
        out.push_str("},\"buckets\":");
        out.push_str(&count.to_string());
        if let Some(cursor) = next {
            out.push_str(",\"next_cursor\":");
            cursor.write(&mut out);
        }
        out.push('}');
        resp.send(200, JSON, out.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::Cursor;

    #[test]
    fn a_cursor_reads_back_and_a_bad_one_is_none() {
        let mut out = String::new();
        Cursor { bucket: 7, page: 2 }.write(&mut out);
        assert_eq!(out, "\"7-2\"");
        assert_eq!(Cursor::parse("7-2"), Some(Cursor { bucket: 7, page: 2 }));
        for bad in ["", "7", "7-", "-2", "a-b", "7-2-1"] {
            assert_eq!(Cursor::parse(bad), None, "{bad}");
        }
    }
}
