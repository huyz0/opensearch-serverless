//! The create check of a release: only the released name is created, and
//! only while Java still holds that index, open, under the same uuid and
//! with its write block applied, asked afresh just before the create.

use oss_meta::{CreateCheck, MetaError};

use super::java_index::JavaIndex;

/// A fresh look at the released index in Java.
pub type Look = Box<dyn Fn() -> Result<Option<JavaIndex>, String> + Send + Sync>;

/// The check of the release of `name`, Java's index `uuid`.
pub struct ReleaseOf {
    name: String,
    uuid: String,
    look: Look,
}

impl ReleaseOf {
    /// The check of the release of `name` under `uuid`, looking at Java with `look`.
    #[must_use]
    pub fn new(name: &str, uuid: &str, look: Look) -> Self {
        Self {
            name: name.to_owned(),
            uuid: uuid.to_owned(),
            look,
        }
    }
}

impl CreateCheck for ReleaseOf {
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
