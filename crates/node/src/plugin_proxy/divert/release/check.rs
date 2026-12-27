//! The create check of a release: only the released name is created, and
//! only while Java still holds that index as planned, open, under the same
//! uuid, its mapping, settings and aliases unchanged (Java's write block
//! lets those through), and with its write block applied, asked afresh
//! just before the create.
//!
//! An applied write block does not show it was verified: one set through
//! `PUT _settings` reads the same, and members do not honour it. The
//! release must have set it with `_block/write` and seen every shard
//! acknowledge. This check replaces the store's own, so the release asks
//! about the security plugin itself.

use oss_meta::{CreateCheck, MetaError};

use super::java_index::JavaIndex;

/// A fresh look at the released index in Java.
pub type Look<'a> = Box<dyn Fn() -> Result<Option<JavaIndex>, String> + Send + Sync + 'a>;

/// The check of the release of `name`, as Java held it when planned.
pub struct ReleaseOf<'a> {
    name: String,
    uuid: String,
    versions: [i64; 3],
    look: Look<'a>,
}

impl<'a> ReleaseOf<'a> {
    /// The check of the release of `name` as `planned`, looking at Java
    /// with `look`.
    #[must_use]
    pub fn new(name: &str, planned: &JavaIndex, look: Look<'a>) -> Self {
        Self {
            name: name.to_owned(),
            uuid: planned.uuid.clone(),
            versions: planned.versions,
            look,
        }
    }
}

impl CreateCheck for ReleaseOf<'_> {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        if name != self.name {
            return Err(refused(format!(
                "[{name}] is not the index being released, [{}]",
                self.name
            )));
        }
        let held = (self.look)().map_err(|e| MetaError::Refused {
            status: 503,
            kind: "release_check_exception",
            reason: format!("the release of [{name}] could not look at the stock cluster: {e}"),
        })?;
        let Some(java) = held else {
            return Err(refused(format!(
                "the stock cluster no longer holds [{name}]"
            )));
        };
        if java.uuid != self.uuid {
            return Err(refused(format!(
                "[{name}] in the stock cluster is now [{}], not the released [{}]",
                java.uuid, self.uuid
            )));
        }
        if java.versions != self.versions {
            return Err(refused(format!(
                "[{name}] in the stock cluster changed its mapping, settings or aliases since the release planned it"
            )));
        }
        if !java.open {
            return Err(refused(format!(
                "[{name}] in the stock cluster is not open"
            )));
        }
        if !java.write_block {
            return Err(refused(format!(
                "[{name}] in the stock cluster lost its write block"
            )));
        }
        Ok(())
    }
}

fn refused(reason: String) -> MetaError {
    MetaError::Refused {
        status: 409,
        kind: "release_check_exception",
        reason,
    }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
