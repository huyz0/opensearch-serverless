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
use crate::diff::{MapDiffCodec, read_string_key, write_string_key};
use crate::error::StateError;
use crate::map::Map;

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
    /// The diff from `before` to `after`, two unequal customs of this
    /// name, in the form its diffs take on the wire (`diff(previous)`).
    ///
    /// # Errors
    ///
    /// Either is not a custom of this codec's type.
    fn diff(
        &self,
        before: &dyn Custom,
        after: &dyn Custom,
    ) -> Result<Box<dyn CustomDiff>, StateError>;
}

/// The codecs a node decodes customs with, by scope and name.
#[derive(Clone)]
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
        Self {
            codecs: BTreeMap::new(),
        }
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

/// The map diff codec of a customs map (`CUSTOM_VALUE_SERIALIZER` in
/// `Metadata` and `ClusterState`): values and diffs read by their key.
pub struct CustomsCodec<'c> {
    /// Which customs.
    pub scope: CustomScope,
    /// The version and registry.
    pub ctx: &'c WireCtx<'c>,
}

impl MapDiffCodec<String, Box<dyn Custom>, Box<dyn CustomDiff>> for CustomsCodec<'_> {
    fn read_key(&self, input: &mut Input<'_>) -> Result<String, StateError> {
        read_string_key(input)
    }
    fn write_key(&self, out: &mut Output<'_>, key: &String) -> Result<(), StateError> {
        write_string_key(out, key)
    }
    fn read_value(
        &self,
        input: &mut Input<'_>,
        key: &String,
    ) -> Result<Box<dyn Custom>, StateError> {
        read_keyed(input, self.scope, key, self.ctx)
    }
    fn write_value(&self, out: &mut Output<'_>, value: &Box<dyn Custom>) -> Result<(), StateError> {
        value.write(out, self.ctx)
    }
    fn read_diff(
        &self,
        input: &mut Input<'_>,
        key: &String,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        self.ctx
            .customs()
            .codec(self.scope, key)?
            .read_diff(input, self.ctx)
    }
    fn write_diff(
        &self,
        out: &mut Output<'_>,
        diff: &Box<dyn CustomDiff>,
    ) -> Result<(), StateError> {
        diff.write(out, self.ctx)
    }
    fn apply(
        &self,
        diff: &Box<dyn CustomDiff>,
        before: Option<&Box<dyn Custom>>,
    ) -> Result<Box<dyn Custom>, StateError> {
        let before = before
            .ok_or_else(|| StateError::mismatch("a customs map", "a diff for a missing custom"))?;
        diff.apply(before.as_ref())
    }
}

/// Reads a customs map in full form: a count, then each named custom.
///
/// # Errors
///
/// As [`read_named`].
pub fn read_customs(
    input: &mut Input<'_>,
    scope: CustomScope,
    ctx: &WireCtx<'_>,
) -> Result<Map<String, Box<dyn Custom>>, StateError> {
    let count = input.count(2, "customs")?;
    let mut customs = Map::new();
    for _ in 0..count {
        let custom = read_named(input, scope, ctx)?;
        customs.insert(custom.name().to_owned(), custom);
    }
    Ok(customs)
}

/// Writes a customs map in full form, leaving out those an older version
/// would not know (`FeatureAware.shouldSerialize`).
///
/// # Errors
///
/// As [`write_named`].
pub fn write_customs(
    out: &mut Output<'_>,
    customs: &Map<String, Box<dyn Custom>>,
    ctx: &WireCtx<'_>,
) -> Result<(), StateError> {
    let fits = |c: &dyn Custom| c.minimal_supported_version() <= ctx.version();
    out.count(customs.iter().filter(|(_, c)| fits(c.as_ref())).count())?;
    for (_, custom) in customs.iter() {
        if fits(custom.as_ref()) {
            write_named(custom.as_ref(), out, ctx)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "custom_tests.rs"]
mod tests;
