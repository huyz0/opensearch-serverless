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
    /// A marker in a create's own settings: the storage mode names it.
    MarkerInCreate(String),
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

/// A create's settings, split for a stock cluster: what the Java manager is
/// sent, and what the index's bucket record keeps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct CreateSettings {
    /// The storage mode, `None` for a stock index.
    pub(crate) storage: Option<Storage>,
    /// The settings sent to the manager: the request's own, with the marker
    /// in place of the storage mode.
    pub(crate) stock: Vec<(String, String)>,
    /// The `index.serverless.*` settings, the storage mode among them, for
    /// the index's bucket record. Empty for a stock index.
    pub(crate) serverless: Vec<(String, String)>,
}

/// Splits a create's flat settings (`index.` prefix optional, as stock
/// reads them) for a stock cluster: `index.serverless.storage.mode` becomes
/// the marker, and every `index.serverless.*` setting moves to the bucket
/// record, as the manager refuses them.
///
/// # Errors
///
/// An unknown storage mode, a serverless setting without one, or a marker
/// set by hand.
pub(crate) fn create_settings(
    requested: &[(String, String)],
) -> Result<CreateSettings, MarkerError> {
    let mut split = CreateSettings::default();
    for (key, value) in requested {
        let key = if key.starts_with("index.") {
            key.clone()
        } else {
            // ALLOC: one key of a create's settings, once a create.
            format!("index.{key}")
        };
        if key.starts_with(MARKER_PREFIX) {
            return Err(MarkerError::MarkerInCreate(key));
        }
        if key == STORAGE_MODE_KEY {
            let mode =
                Storage::by_name(value).ok_or_else(|| MarkerError::UnknownMode(value.clone()))?;
            split.storage = Some(mode);
        }
        if key.starts_with(SERVERLESS_PREFIX) {
            split.serverless.push((key, value.clone()));
        } else {
            split.stock.push((key, value.clone()));
        }
    }
    match split.storage {
        Some(mode) => split
            .stock
            .push((mode.marker().to_owned(), "true".to_owned())),
        None => {
            if let Some((key, _)) = split.serverless.first() {
                return Err(MarkerError::NoMode(key.clone()));
            }
        }
    }
    Ok(split)
}

/// The storage mode setting as a serverless index's settings show it, for
/// an index whose bucket record does not hold it.
pub(crate) fn mode_setting(storage: Storage) -> (&'static str, &'static str) {
    (STORAGE_MODE_KEY, storage.name())
}
