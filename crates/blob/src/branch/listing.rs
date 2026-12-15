//! Merge two sorted descriptor streams. Never enumerate the parent for GC.
//! A single-index mount can locate its one parent descriptor directly.

use super::*;
use crate::store::check_list;
use std::collections::BTreeMap;

impl BranchStore {
    pub(super) fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        let max = check_list(prefix, after, limit)?;
        if prefix.contains(['\\', ':', '\0']) || prefix.split('/').any(|s| matches!(s, "." | ".."))
        {
            return Err(INVALID);
        }
        let descriptors = prefix.starts_with("indices/");
        if !descriptors {
            let start = after.map(|k| [self.local.as_str(), k].concat());
            // LIST: a maintenance pass visits only its own physical namespace.
            return self.inner.list_prefix(
                &[&self.local, prefix].concat(),
                start.as_deref(),
                max,
                &mut |key, len| {
                    if let Some(k) = key.strip_prefix(&self.local) {
                        visit(k, len);
                    }
                },
            );
        }
        let mut cursor = after.map(str::to_owned);
        let mut count = 0usize;
        let mut source = None;
        if descriptors && let Some(index) = &self.index {
            // ALLOC: a single inherited descriptor key.
            let key = ["indices/", index].concat();
            if key.starts_with(prefix)
                && after.is_none_or(|a| key.as_str() > a)
                && let Some(meta) = self.inner.head(&self.parent(&key)?)?
            {
                source = Some((key, meta.len));
            }
        }
        loop {
            // ALLOC: two pages of at most 64 bounded keys each.
            let mut entries = BTreeMap::new();
            let mut boundary: Option<String> = None;
            let page_limit = max.saturating_sub(count).clamp(1, 64);
            if let Some((key, len)) = &source
                && cursor.as_ref().is_none_or(|s| key > s)
            {
                entries.insert(key.clone(), *len);
            }
            for root in [&self.source, &self.local] {
                if root == &self.source && (!descriptors || self.index.is_some()) {
                    continue;
                }
                let mut last = None;
                let start = cursor.as_deref().map(|k| [root, k].concat());
                // LIST: explicit logical enumeration, one bounded page per visible namespace.
                let list = self.inner.list_prefix(
                    &[root, prefix].concat(),
                    start.as_deref(),
                    page_limit,
                    &mut |key, len| {
                        if let Some(key) = key.strip_prefix(root) {
                            // ALLOC: one cursor and at most 64 keys per namespace.
                            last = Some(key.to_owned());
                            entries.insert(key.to_owned(), len);
                        }
                    },
                )?;
                if list.truncated {
                    let last = last.ok_or(BlobError::Protocol("empty truncated branch listing"))?;
                    if boundary.as_ref().is_none_or(|b| &last < b) {
                        boundary = Some(last);
                    }
                }
            }
            for (key, len) in entries {
                if boundary.as_ref().is_some_and(|end| &key > end) {
                    break;
                }
                if len == 8 && self.register(&key) {
                    continue;
                }
                if count == max {
                    return Ok(ListPage {
                        keys: count,
                        truncated: true,
                    });
                }
                visit(&key, len);
                count = count.saturating_add(1);
            }
            if boundary.is_none() || count == max {
                return Ok(ListPage {
                    keys: count,
                    truncated: boundary.is_some(),
                });
            }
            if boundary <= cursor {
                return Err(BlobError::Protocol("branch listing made no progress"));
            }
            cursor = boundary;
        }
    }
}
