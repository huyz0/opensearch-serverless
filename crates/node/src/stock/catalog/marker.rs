//! The marker a stock cluster stores for a serverless index, and the one
//! place in stock mode that maps it to and from the storage mode (ADR 0218,
//! "Marker").
//!
//! The Java cluster manager refuses `index.serverless.storage.mode`, so a
//! serverless index carries `index.routing.allocation.require.oss_storage_hybrid:
//! true` (or `..._ebs`) instead: a setting stock accepts and places with its
//! own `FilterAllocationDecider` on the nodes announcing the attribute.

use oss_format::{EngineCaps, STORAGE_MODE_KEY};
use oss_stock_cluster_state::{SettingValue, Settings};

use super::settings::ServerlessSettings;

/// What every marker key starts with.
const MARKER_PREFIX: &str = "index.routing.allocation.require.oss_storage_";
/// What every serverless index setting starts with.
pub(crate) const SERVERLESS_PREFIX: &str = "index.serverless.";

/// The storage mode of a serverless index in a stock cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Storage {
    /// Segments in the bucket, the object store the durable tier.
    Hybrid,
    /// Segments on node disks in two zones, writes on the quorum log.
    Ebs,
}

impl Storage {
    /// Every mode, in the order errors name them.
    const ALL: [Self; 2] = [Self::Hybrid, Self::Ebs];

    /// The mode's name, as `index.serverless.storage.mode` spells it.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Ebs => "ebs",
        }
    }

    /// The marker setting a stock cluster stores for the mode.
    pub(crate) const fn marker(self) -> &'static str {
        match self {
            Self::Hybrid => "index.routing.allocation.require.oss_storage_hybrid",
            Self::Ebs => "index.routing.allocation.require.oss_storage_ebs",
        }
    }

    /// What the mode's engine can and must do.
    pub(crate) const fn caps(self) -> EngineCaps {
        match self {
            Self::Hybrid => EngineCaps::HYBRID,
            Self::Ebs => EngineCaps::EBS,
        }
    }

    fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }
}

/// A marker or a create's settings this node refuses, named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MarkerError {
    /// A key under the marker prefix that names no storage mode.
    UnknownMarker(String),
    /// A marker set to anything but `true`.
    NotTrue(&'static str),
    /// Both markers on one index.
    Both,
    /// A storage mode setting naming no mode.
    UnknownMode(String),
    /// A serverless setting on an index created without a storage mode.
    NoMode(String),
    /// A marker or record setting in a create's own settings: the storage
    /// mode and the creator set them.
    MarkerInCreate(String),
    /// The serverless settings cannot make a record.
    Record(String),
}

impl std::fmt::Display for MarkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownMarker(key) => {
                write!(f, "[{key}] names no storage mode (hybrid or ebs)")
            }
            Self::NotTrue(key) => write!(f, "[{key}] must be true"),
            Self::Both => write!(
                f,
                "an index carries both [{}] and [{}]",
                Storage::Hybrid.marker(),
                Storage::Ebs.marker()
            ),
            Self::UnknownMode(value) => write!(
                f,
                "[{STORAGE_MODE_KEY}] is [{value}]: a stock cluster's serverless index is hybrid or ebs"
            ),
            Self::NoMode(key) => write!(
                f,
                "[{key}] needs [{STORAGE_MODE_KEY}]: a stock cluster's index without it is a stock index"
            ),
            Self::MarkerInCreate(key) => {
                write!(f, "[{key}] is set by [{STORAGE_MODE_KEY}], not on its own")
            }
            Self::Record(why) => write!(f, "the index.serverless.* settings: {why}"),
        }
    }
}

/// The storage mode `settings` mark, or `None` for a stock index.
///
/// # Errors
///
/// A key under the marker prefix naming no mode, a marker not `true`, or
/// both markers.
pub(crate) fn marked(settings: &Settings) -> Result<Option<Storage>, MarkerError> {
    let mut found = None;
    for (key, value) in settings.0.iter() {
        let Some(suffix) = key.strip_prefix(MARKER_PREFIX) else {
            continue;
        };
        let Some(mode) = Storage::by_name(suffix) else {
            return Err(MarkerError::UnknownMarker(key.clone()));
        };
        if !matches!(value, SettingValue::String(v) if v == "true") {
            return Err(MarkerError::NotTrue(mode.marker()));
        }
        if found.replace(mode).is_some() {
            return Err(MarkerError::Both);
        }
    }
    Ok(found)
}

/// The stock setting naming an index's bucket record, as a no-op
/// allocation filter: no node carries the attribute, so stock's
/// `FilterAllocationDecider` never excludes a node for it, and the manager
/// accepts any value for a group setting. A new value, written by a Rust
/// node after it wrote the record under that id, moves the settings
/// version and tells every node to read the new record.
pub(crate) const RECORD_KEY: &str = "index.routing.allocation.exclude.oss_settings_record";

/// The index setting a release in progress marks its index with,
/// `<index uuid>:<release id>`: while an index carries it, a member collects
/// none of its packs. No node carries the attribute it names, so it moves
/// no shard. A create may not set it.
pub(crate) const RELEASE_MARK: &str = "index.routing.allocation.exclude.oss_release";

/// A create's settings, split for a stock cluster: what the Java manager is
/// sent, and the record its creator writes first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct CreateSettings {
    /// The storage mode, `None` for a stock index.
    pub(crate) storage: Option<Storage>,
    /// The settings sent to the manager: the request's own, with the marker
    /// in place of the storage mode and [`RECORD_KEY`] naming the record.
    pub(crate) stock: Vec<(String, String)>,
    /// The `index.serverless.*` settings, the storage mode among them, to
    /// write as the record before the create. `None` for a stock index.
    pub(crate) record: Option<ServerlessSettings>,
}

/// Splits a create's flat settings (`index.` prefix optional, as stock
/// reads them) for a stock cluster: `index.serverless.storage.mode` becomes
/// the marker, every `index.serverless.*` setting moves to the record
/// `record_id` names, and [`RECORD_KEY`] names it. The caller writes the
/// record ([`super::Catalog::write_record`]) before it sends the create, so
/// every node that sees the index can read it.
///
/// # Errors
///
/// An unknown storage mode, a serverless setting without one, a marker or
/// record setting set by hand, a key given twice, or a record too large.
pub(crate) fn create_settings(
    requested: &[(String, String)],
    record_id: &str,
) -> Result<CreateSettings, MarkerError> {
    let mut split = CreateSettings::default();
    let mut serverless = Vec::new();
    for (key, value) in requested {
        let key = if key.starts_with("index.") {
            key.clone()
        } else {
            // ALLOC: one key of a create's settings, once a create.
            format!("index.{key}")
        };
        if key.starts_with(MARKER_PREFIX) || key == RECORD_KEY || key == RELEASE_MARK {
            return Err(MarkerError::MarkerInCreate(key));
        }
        if key == STORAGE_MODE_KEY {
            let mode =
                Storage::by_name(value).ok_or_else(|| MarkerError::UnknownMode(value.clone()))?;
            split.storage = Some(mode);
        }
        if key.starts_with(SERVERLESS_PREFIX) {
            serverless.push((key, value.clone()));
        } else {
            split.stock.push((key, value.clone()));
        }
    }
    match split.storage {
        Some(mode) => {
            let record = ServerlessSettings::new(serverless).map_err(MarkerError::Record)?;
            split
                .stock
                .push((mode.marker().to_owned(), "true".to_owned()));
            split
                .stock
                .push((RECORD_KEY.to_owned(), record_id.to_owned()));
            split.record = Some(record);
        }
        None => {
            if let Some((key, _)) = serverless.first() {
                return Err(MarkerError::NoMode(key.clone()));
            }
        }
    }
    Ok(split)
}

/// The setting naming an index's storage mode, for a message or a check
/// outside the catalog.
pub(crate) const fn mode_key() -> &'static str {
    STORAGE_MODE_KEY
}

/// The storage mode setting as a serverless index's settings show it, for
/// an index whose bucket record does not hold it.
pub(crate) fn mode_setting(storage: Storage) -> (&'static str, &'static str) {
    (STORAGE_MODE_KEY, storage.name())
}
