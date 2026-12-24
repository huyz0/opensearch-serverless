//! What every read and write of a cluster state needs besides the bytes:
//! the wire version and the customs to decode with.

use oss_transport::version::WireVersion;

use crate::custom::CustomRegistry;
use crate::error::StateError;

/// The version a state is read or written at, and the custom codecs.
#[derive(Debug, Clone, Copy)]
pub struct WireCtx<'r> {
    version: WireVersion,
    customs: &'r CustomRegistry,
}

impl<'r> WireCtx<'r> {
    /// A context at `version`.
    ///
    /// # Errors
    ///
    /// [`StateError::UnsupportedVersion`] for any version but 3.10.0
    /// (`WireVersion::SHELL`), the one the recorded fixtures cover.
    pub fn new(version: WireVersion, customs: &'r CustomRegistry) -> Result<Self, StateError> {
        if version != WireVersion::SHELL {
            return Err(StateError::UnsupportedVersion { id: version.id() });
        }
        Ok(Self { version, customs })
    }

    /// The wire version.
    pub fn version(&self) -> WireVersion {
        self.version
    }

    /// The custom codecs.
    pub fn customs(&self) -> &'r CustomRegistry {
        self.customs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_shell_version_is_spoken() {
        let registry = CustomRegistry::empty();
        let ctx = WireCtx::new(WireVersion::SHELL, &registry).expect("3.10.0");
        assert_eq!(ctx.version(), WireVersion::SHELL);
        assert_eq!(ctx.customs().names(crate::CustomScope::Metadata).count(), 0);
        assert_eq!(
            WireCtx::new(WireVersion::from_id(3_090_099), &registry).err(),
            Some(StateError::UnsupportedVersion { id: 3_090_099 })
        );
    }
}
