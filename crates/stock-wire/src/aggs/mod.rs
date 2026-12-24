//! `InternalAggregations` on the wire, for the aggregations the Rust reader
//! serves.

use oss_transport::stream::{Input, Output};

use crate::Error;

/// `InternalAggregations`: the aggregation results of one shard or of a
/// reduce. Empty until the aggregation codecs land; the search results
/// that carry it call [`InternalAggregations::read`] and
/// [`InternalAggregations::write`] from the start.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct InternalAggregations {}

impl InternalAggregations {
    /// `InternalAggregations.readFrom`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] until the aggregation codecs land.
    pub fn read(_input: &mut Input<'_>) -> Result<Self, Error> {
        Err(Error::unsupported(
            "aggregation results",
            "InternalAggregations",
        ))
    }

    /// `InternalAggregations.writeTo`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] until the aggregation codecs land.
    pub fn write(&self, _out: &mut Output<'_>) -> Result<(), Error> {
        Err(Error::unsupported(
            "aggregation results",
            "InternalAggregations",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_refused_until_ported() {
        let refused = Error::unsupported("aggregation results", "InternalAggregations");
        assert_eq!(
            InternalAggregations::read(&mut Input::new(&[])).unwrap_err(),
            refused
        );
        let mut buf = Vec::new();
        assert_eq!(
            InternalAggregations {}
                .write(&mut Output::new(&mut buf, 8))
                .unwrap_err(),
            refused
        );
    }
}
