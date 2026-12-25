//! `BucketOrder` on the wire: how terms and histogram buckets are sorted.
//!
//! Ported from `InternalOrder.Streams.readOrder` and `writeOrder` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::search::wire::preallocated;

/// How deep compound orders may nest. Java builds them one level deep;
/// deeper bytes are refused rather than recursed into.
const MAX_ORDER_DEPTH: usize = 8;

/// A bucket order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketOrder {
    /// `_count` descending, id 1.
    CountDesc,
    /// `_count` ascending, id 2.
    CountAsc,
    /// `_key` descending, id 3.
    KeyDesc,
    /// `_key` ascending, id 4.
    KeyAsc,
    /// By a sub-aggregation's value, id 0.
    Aggregation {
        /// The aggregation path, as `AggregationPath.toString` wrote it.
        path: String,
        /// Ascending.
        asc: bool,
    },
    /// Several orders in turn, id -1.
    Compound(Vec<BucketOrder>),
}

impl BucketOrder {
    /// `InternalOrder.Streams.readOrder`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an unknown order id; a wire error when
    /// the bytes end early or compound orders nest too deep.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        read_at(input, 0)
    }

    /// `InternalOrder.Streams.writeOrder`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match self {
            Self::CountDesc => out.byte(1)?,
            Self::CountAsc => out.byte(2)?,
            Self::KeyDesc => out.byte(3)?,
            Self::KeyAsc => out.byte(4)?,
            Self::Aggregation { path, asc } => {
                out.byte(0)?;
                out.bool(*asc)?;
                out.string(path)?;
            }
            Self::Compound(orders) => {
                out.byte(0xFF)?;
                out.count(orders.len())?;
                for order in orders {
                    order.write(out)?;
                }
            }
        }
        Ok(())
    }
}

fn read_at(input: &mut Input<'_>, depth: usize) -> Result<BucketOrder, Error> {
    let what = "a bucket order";
    Ok(match input.byte(what)? {
        1 => BucketOrder::CountDesc,
        2 => BucketOrder::CountAsc,
        3 => BucketOrder::KeyDesc,
        4 => BucketOrder::KeyAsc,
        0 => {
            let asc = input.bool(what)?;
            BucketOrder::Aggregation {
                path: input.string(what)?,
                asc,
            }
        }
        0xFF => {
            if depth >= MAX_ORDER_DEPTH {
                return Err(Error::malformed(what, "compound orders nest too deep"));
            }
            // ALLOC: each order takes at least one byte; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
            let count = input.count(1, what)?;
            let mut orders = preallocated(count);
            for _ in 0..count {
                orders.push(read_at(input, depth.saturating_add(1))?);
            }
            BucketOrder::Compound(orders)
        }
        other => {
            return Err(Error::unsupported(
                what,
                i8::from_be_bytes([other]).to_string(),
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(order: &BucketOrder) -> Vec<u8> {
        let mut buf = Vec::new();
        order.write(&mut Output::new(&mut buf, 1 << 16)).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(&BucketOrder::read(&mut input).unwrap(), order);
        assert_eq!(input.remaining(), 0);
        buf
    }

    #[test]
    fn every_order_round_trips() {
        assert_eq!(round_trip(&BucketOrder::CountDesc), [1]);
        assert_eq!(round_trip(&BucketOrder::KeyAsc), [4]);
        let by_agg = BucketOrder::Aggregation {
            path: "m.value".into(),
            asc: false,
        };
        assert_eq!(round_trip(&by_agg), b"\x00\x00\x07m.value");
        let compound = BucketOrder::Compound(vec![by_agg, BucketOrder::KeyAsc]);
        assert_eq!(round_trip(&compound)[..2], [0xFF, 2]);
        round_trip(&BucketOrder::CountAsc);
        round_trip(&BucketOrder::KeyDesc);
    }

    #[test]
    fn an_unknown_id_and_deep_nesting_are_refused() {
        assert_eq!(
            BucketOrder::read(&mut Input::new(&[5])).unwrap_err(),
            Error::unsupported("a bucket order", "5")
        );
        let deep: Vec<u8> = std::iter::repeat_n([0xFF, 1], 9)
            .flatten()
            .chain([1])
            .collect();
        assert!(matches!(
            BucketOrder::read(&mut Input::new(&deep)).unwrap_err(),
            Error::Wire(_)
        ));
        let ok: Vec<u8> = std::iter::repeat_n([0xFF, 1], 8)
            .flatten()
            .chain([1])
            .collect();
        BucketOrder::read(&mut Input::new(&ok)).unwrap();
    }
}
