//! The index a bulk item names, resolved once a request: an alias stands
//! for its write index, and the item then carries that index's name.

use oss_rest::{Exception, Meta};

use super::{Bulk, IndexInfo, Target};

/// The most indexes one request makes, so a bulk of many names cannot make them all.
const MAX_MADE: usize = 100;

impl<T: Target> Bulk<'_, T> {
    /// The index `name` stands for, remembered for the rest of the request,
    /// and whether `name` is an alias of it. A resolved alias is remembered
    /// under the index's name too, which its groups are keyed by.
    pub(super) fn known(&mut self, name: &str) -> Result<Option<(IndexInfo, bool)>, Exception> {
        let found = match self.indexes.get(name) {
            Some(known) => known.clone(),
            None => {
                let found = self.target.resolve(name);
                self.remember(name, &found);
                if let Ok(Some(info)) = &found
                    && info.name != name
                    && !self.indexes.contains_key(&info.name)
                {
                    let concrete = Ok(Some(info.clone()));
                    self.remember(&info.name.clone(), &concrete);
                }
                found
            }
        };
        Ok(found?.map(|info| {
            let via_alias = info.name != name;
            (info, via_alias)
        }))
    }

    /// Makes the index `name` for an item that named none, when the target lets
    /// a write do so, and looks it up again; the lookup's answer, which stays
    /// `None` when nothing was made.
    pub(super) fn made(
        &mut self,
        name: &str,
    ) -> Result<Option<(IndexInfo, bool)>, (u16, Exception)> {
        let answer = match self.made.get(name) {
            Some(answer) => answer.clone(),
            None if self.made.len() >= MAX_MADE => Err((
                400,
                Exception::new(
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!("a request may create at most {MAX_MADE} indices"),
                ),
            )),
            None => self.target.auto_create(name),
        };
        // ALLOC: one entry a name asked for, at most MAX_MADE.
        self.made.insert(name.to_owned(), answer.clone());
        if !answer? {
            return Ok(None);
        }
        if let Some(Ok(None)) = self.indexes.remove(name) {
            self.indexes_held = self.indexes_held.saturating_sub(name.len());
        }
        self.known(name).map_err(|e| (lookup_status(&e), e))
    }

    fn remember(&mut self, name: &str, found: &Result<Option<IndexInfo>, Exception>) {
        let held = match found {
            Ok(info) => info.as_ref().map_or(0, IndexInfo::held_bytes),
            Err(e) => e.reason().len(),
        };
        self.indexes_held = self
            .indexes_held
            .saturating_add(name.len())
            .saturating_add(held);
        // ALLOC: one entry a distinct name the request gives, and one an index an alias stands for.
        self.indexes.insert(name.to_owned(), found.clone());
    }
}

/// The type of an item's error when the store could not say whether its
/// index exists (not a stock type): answered 503, never taken for a
/// missing index, so no write makes one then.
pub const STORE_UNAVAILABLE: &str = "store_unavailable_exception";

/// The error of a lookup of `index` the store could not answer, for `why`.
#[must_use]
pub fn lookup_unavailable(index: &str, why: &str) -> Exception {
    // ALLOC: error path; one message.
    let reason = format!("index [{index}] could not be looked up: {why}");
    // ALLOC: error path; the name once.
    Exception::new(STORE_UNAVAILABLE, reason).with_meta("index", Meta::Str(index.to_owned()))
}

/// The status of a request or item whose index lookup failed with `error`:
/// 503 when the store did not answer, else 400.
#[must_use]
pub fn lookup_status(error: &Exception) -> u16 {
    if error.kind() == STORE_UNAVAILABLE {
        503
    } else {
        400
    }
}

/// The 404 of an item naming no index and no alias.
pub(super) fn missing(index: &str, require_alias: bool) -> Exception {
    if require_alias {
        return not_alias(index);
    }
    // ALLOC: error path; one message.
    let reason = format!("no such index [{index}]");
    // ALLOC: error path; the name, twice.
    Exception::new("index_not_found_exception", reason)
        .with_meta("index", Meta::Str(index.to_owned()))
        .with_meta("resource.id", Meta::Str(index.to_owned()))
        .with_meta("resource.type", Meta::Str("index_expression".into()))
        .with_meta("index_uuid", Meta::Str("_na_".into()))
}

/// The 404 of an item that asks for an alias and names none.
pub(super) fn not_alias(index: &str) -> Exception {
    // ALLOC: error path; one message.
    let reason = format!(
        "no such index [{index}] and [require_alias] request flag is [true] and [{index}] is not an alias"
    );
    // ALLOC: error path; the name once.
    Exception::new("index_not_found_exception", reason)
        .with_meta("index", Meta::Str(index.to_owned()))
        .with_meta("index_uuid", Meta::Str("_na_".into()))
}
