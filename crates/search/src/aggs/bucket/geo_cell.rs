//! The three grids' cells behind one name: what each kind of `geo*_grid`
//! maps a point to, how its precision is checked and how a cell's key is
//! written.

use super::{geo_cell_geohash as geohash, geo_cell_hex as hex, geo_cell_tile as tile};

/// A kind of grid aggregation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridKind {
    /// `geohash_grid`.
    Geohash,
    /// `geotile_grid`.
    Tile,
    /// `geohex_grid`.
    Hex,
}

impl GridKind {
    /// The aggregation's type name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Geohash => "geohash_grid",
            Self::Tile => "geotile_grid",
            Self::Hex => "geohex_grid",
        }
    }

    /// Whether this node runs the kind.
    pub fn served(self) -> bool {
        match self {
            Self::Geohash => true,
            Self::Tile => tile::SERVED,
            Self::Hex => hex::SERVED,
        }
    }

    /// The precision when a request names none.
    pub fn default_precision(self) -> u8 {
        match self {
            Self::Geohash => geohash::DEFAULT_PRECISION,
            Self::Tile => tile::DEFAULT_PRECISION,
            Self::Hex => hex::DEFAULT_PRECISION,
        }
    }

    /// The precision of `value`, or the message of the refusal of one out of
    /// range.
    ///
    /// # Errors
    ///
    /// The message of the `IllegalArgumentException`.
    pub fn validate_precision(self, value: i64) -> Result<u8, String> {
        match self {
            Self::Geohash => geohash::validate_precision(value),
            Self::Tile => tile::validate_precision(value),
            Self::Hex => hex::validate_precision(value),
        }
    }

    /// The cell of the point `(lat, lon)` at `precision`.
    pub fn encode(self, lat: f64, lon: f64, precision: u8) -> i64 {
        match self {
            Self::Geohash => geohash::encode(lat, lon, precision),
            Self::Tile => tile::encode(lat, lon, precision),
            Self::Hex => hex::encode(lat, lon, precision),
        }
    }

    /// The text a cell's key is written as.
    pub fn key_text(self, cell: i64) -> String {
        match self {
            Self::Geohash => geohash::key_text(cell),
            Self::Tile => tile::key_text(cell),
            Self::Hex => hex::key_text(cell),
        }
    }
}
