//! Customs: the named values `Metadata` and `ClusterState` carry that this
//! crate does not model itself, decoded through a registry.
//!
//! Ported from the `NamedWriteableRegistry` entries for `Metadata.Custom`,
//! `ClusterState.Custom` and their `NamedDiff`s
//! (`server/src/main/java/org/opensearch/cluster/NamedDiffableValueSerializer.java`,
//! `ClusterModule.getNamedWriteables`). Java writes a custom as its name and
//! then its fields, with no length: a reader that does not know a name
//! cannot find the next custom, so an unknown name refuses the whole state.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use crate::ctx::WireCtx;
use crate::error::StateError;

/// Which of the two custom namespaces a custom belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CustomScope {
    /// `Metadata.Custom`: repositories, ingest pipelines, index graveyard...
    Metadata,
    /// `ClusterState.Custom`: snapshots in progress, restores...
    ClusterState,
}

impl CustomScope {
    /// The Java interface the scope's customs implement.
    pub fn java_name(self) -> &'static str {
        match self {
            Self::Metadata => "Metadata.Custom",
            Self::ClusterState => "ClusterState.Custom",
        }
    }
}

/// A decoded custom value.
pub trait Custom: fmt::Debug + Send + Sync + Any {
    /// Its writeable name (`getWriteableName`).
    fn name(&self) -> &str;
    /// The oldest version it is written to (`getMinimalSupportedVersion`):
    /// a state written for an older node leaves it out, as
    /// `FeatureAware.shouldSerialize` does.
    fn minimal_supported_version(&self) -> WireVersion;
    /// Writes its fields, without its name (`writeTo`).
    ///
    /// # Errors
    ///
    /// As the stream writes.
    fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError>;
    /// Whether `other` is the same custom with equal content.
    fn eq_custom(&self, other: &dyn Custom) -> bool;
    /// A boxed copy.
    fn clone_custom(&self) -> Box<dyn Custom>;
    /// For a codec's own downcast in [`Custom::eq_custom`] and
    /// [`CustomDiff::apply`].
    fn as_any(&self) -> &dyn Any;
}

impl Clone for Box<dyn Custom> {
    fn clone(&self) -> Self {
        self.clone_custom()
    }
}

impl PartialEq for Box<dyn Custom> {
    fn eq(&self, other: &Self) -> bool {
        self.eq_custom(other.as_ref())
    }
}

/// A decoded diff of a custom (a `NamedDiff`).
pub trait CustomDiff: fmt::Debug + Send + Sync {
    /// The oldest version it is written to (`NamedDiff.getMinimalSupportedVersion`).
    fn minimal_supported_version(&self) -> WireVersion;
    /// Writes the diff, without the custom's name.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError>;
    /// The custom after the diff, from the one before.
    ///
    /// # Errors
    ///
    /// [`StateError::DiffMismatch`] when `before` is not the kind of
    /// custom the diff is of.
    fn apply(&self, before: &dyn Custom) -> Result<Box<dyn Custom>, StateError>;
    /// A boxed copy.
    fn clone_diff(&self) -> Box<dyn CustomDiff>;
}

impl Clone for Box<dyn CustomDiff> {
    fn clone(&self) -> Self {
        self.clone_diff()
    }
}

/// Reads one custom, by name, in full and diff form.
///
/// Neither method reads a name: in full form the caller has read it
/// ([`read_named`]), and inside a diff Java reads values and diffs by the
/// map key (`readNamedWriteable(T.class, key)`), with no name on the wire.
/// A value inside a diff is read with [`read_keyed`], never [`read_named`].
pub trait CustomCodec: Send + Sync {
    /// The writeable name it decodes.
    fn name(&self) -> &'static str;
    /// Reads the custom's fields (its name was already read).
    ///
    /// # Errors
    ///
    /// As the stream reads.
    fn read(&self, input: &mut Input<'_>, ctx: &WireCtx<'_>)
    -> Result<Box<dyn Custom>, StateError>;
    /// Reads a diff of the custom (`readNamedWriteable(NamedDiff.class, name)`).
    ///
    /// # Errors
    ///
    /// As the stream reads.
    fn read_diff(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn CustomDiff>, StateError>;
}

/// The codecs a node decodes customs with, by scope and name.
#[derive(Clone, Default)]
pub struct CustomRegistry {
    codecs: BTreeMap<(CustomScope, &'static str), Arc<dyn CustomCodec>>,
}

impl fmt::Debug for CustomRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.codecs.keys()).finish()
    }
}

impl CustomRegistry {
    /// A registry that decodes no custom: every one is refused by name.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Adds a codec.
    ///
    /// # Errors
    ///
    /// [`StateError::DuplicateCustom`] when one is already registered for
    /// the scope and name, as Java's `NamedWriteableRegistry` refuses.
    pub fn register(
        &mut self,
        scope: CustomScope,
        codec: Arc<dyn CustomCodec>,
    ) -> Result<(), StateError> {
        let key = (scope, codec.name());
        if self.codecs.contains_key(&key) {
            return Err(StateError::DuplicateCustom {
                scope,
                // ALLOC: the duplicate's name, once a refusal.
                name: codec.name().to_owned(),
            });
        }
        self.codecs.insert(key, codec);
        Ok(())
    }

    /// The codec for a name, or the refusal that names it.
    ///
    /// # Errors
    ///
    /// [`StateError::UnknownCustom`] when none is registered.
    pub fn codec(&self, scope: CustomScope, name: &str) -> Result<&dyn CustomCodec, StateError> {
        self.codecs
            .iter()
            .find(|((s, n), _)| *s == scope && *n == name)
            .map(|(_, codec)| codec.as_ref())
            .ok_or_else(|| StateError::UnknownCustom {
                scope,
                // ALLOC: the refused name, once a refusal.
                name: name.to_owned(),
            })
    }

    /// The names registered in a scope, sorted.
    pub fn names(&self, scope: CustomScope) -> impl Iterator<Item = &'static str> + '_ {
        self.codecs
            .keys()
            .filter(move |(s, _)| *s == scope)
            .map(|(_, n)| *n)
    }
}

/// Reads a custom in full form: its name, then its fields.
///
/// # Errors
///
/// As the stream reads; [`StateError::UnknownCustom`] for a name with no codec.
pub fn read_named(
    input: &mut Input<'_>,
    scope: CustomScope,
    ctx: &WireCtx<'_>,
) -> Result<Box<dyn Custom>, StateError> {
    let name = input.string("a custom's name")?;
    read_keyed(input, scope, &name, ctx)
}

/// Reads a custom's fields for a name the stream does not carry: a value
/// inside a map diff, keyed by its name. The value must carry that name,
/// as Java asserts.
///
/// # Errors
///
/// As the stream reads; [`StateError::UnknownCustom`] for a name with no
/// codec; malformed when the codec returns a custom of another name.
pub fn read_keyed(
    input: &mut Input<'_>,
    scope: CustomScope,
    name: &str,
    ctx: &WireCtx<'_>,
) -> Result<Box<dyn Custom>, StateError> {
    let custom = ctx.customs().codec(scope, name)?.read(input, ctx)?;
    if custom.name() != name {
        return Err(StateError::malformed(
            "a custom",
            "its codec returned another name",
        ));
    }
    Ok(custom)
}

/// Writes a custom in full form: its name, then its fields.
///
/// # Errors
///
/// As the stream writes.
pub fn write_named(
    custom: &dyn Custom,
    out: &mut Output<'_>,
    ctx: &WireCtx<'_>,
) -> Result<(), StateError> {
    out.string(custom.name())?;
    custom.write(out, ctx)
}

/// The diff every `AbstractNamedDiffable` custom uses (`CompleteNamedDiff`):
/// the whole value after, or nothing when it did not change. The value
/// inside carries no name on the wire.
#[derive(Debug, Clone)]
pub struct CompleteCustomDiff(pub Option<Box<dyn Custom>>);

impl CompleteCustomDiff {
    /// Reads a complete diff whose value `read` decodes.
    ///
    /// # Errors
    ///
    /// As the stream reads and as `read`.
    pub fn read(
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
        read: impl FnOnce(&mut Input<'_>, &WireCtx<'_>) -> Result<Box<dyn Custom>, StateError>,
    ) -> Result<Self, StateError> {
        if input.bool("a complete custom diff")? {
            Ok(Self(Some(read(input, ctx)?)))
        } else {
            Ok(Self(None))
        }
    }
}

impl CustomDiff for CompleteCustomDiff {
    fn minimal_supported_version(&self) -> WireVersion {
        // An unchanged value has nothing to gate; Java's CompleteNamedDiff
        // carries the value's own version.
        self.0.as_ref().map_or(WireVersion::MIN_COMPAT, |value| {
            value.minimal_supported_version()
        })
    }

    fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError> {
        match &self.0 {
            None => Ok(out.bool(false)?),
            Some(value) => {
                out.bool(true)?;
                value.write(out, ctx)
            }
        }
    }

    fn apply(&self, before: &dyn Custom) -> Result<Box<dyn Custom>, StateError> {
        Ok(match &self.0 {
            Some(after) => after.clone_custom(),
            None => before.clone_custom(),
        })
    }

    fn clone_diff(&self) -> Box<dyn CustomDiff> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
#[path = "custom_tests.rs"]
mod tests;
