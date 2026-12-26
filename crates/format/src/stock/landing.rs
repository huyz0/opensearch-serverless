//! A stock landing record: which stock snapshot a hybrid shard's manifest
//! was landed from, and at which manifest generation (oss-meta's delta
//! restore, docs/specs/stock-switch). Four short text lines, written by
//! conditional create and swap beside the manifest; readers and writers of
//! the shard never read it.

/// The record's first line.
const HEADER: &str = "stock-landing 1";
/// The longest record: four short lines of names a stock repository makes.
pub const MAX_LANDING_BYTES: usize = 1024;

/// Which snapshot a shard's manifest holds, as its landing record says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingRecord {
    /// The stock index's id in the repository.
    pub index_id: String,
    /// The snapshot landed, or being landed.
    pub snapshot: String,
    /// Landed or pending.
    pub state: LandingState,
}

/// Where a landing is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingState {
    /// The manifest at `generation` holds the snapshot's files.
    Landed {
        /// The manifest register's generation the landing produced.
        generation: u64,
    },
    /// A delta from snapshot `from`, whose landing is the manifest at
    /// `base`, is being landed.
    Pending {
        /// The manifest generation the delta starts from.
        base: u64,
        /// The snapshot the manifest at `base` holds.
        from: String,
    },
}

impl LandingRecord {
    /// The record's bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: one line of the record, at most MAX_LANDING_BYTES.
        let state = match &self.state {
            LandingState::Landed { generation } => format!("landed {generation}"),
            LandingState::Pending { base, from } => format!("pending {base} {from}"),
        };
        // ALLOC: one record, at most MAX_LANDING_BYTES.
        format!(
            "{HEADER}\nindex {}\nsnapshot {}\n{state}\n",
            self.index_id, self.snapshot
        )
        .into_bytes()
    }

    /// The record in `value`, or `None` when it is not one this code wrote.
    #[must_use]
    pub fn parse(value: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(value).ok()?;
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        // ALLOC: the record's ids, within the value read, at most MAX_LANDING_BYTES.
        let index_id = lines.next()?.strip_prefix("index ")?.to_owned();
        let snapshot = lines.next()?.strip_prefix("snapshot ")?.to_owned();
        let mut state = lines.next()?.split(' ');
        let state = match (state.next()?, state.next(), state.next(), state.next()) {
            ("landed", Some(g), None, None) => LandingState::Landed {
                generation: g.parse().ok()?,
            },
            // ALLOC: as above.
            ("pending", Some(b), Some(from), None) => LandingState::Pending {
                base: b.parse().ok()?,
                from: from.to_owned(),
            },
            _ => return None,
        };
        if lines.next().is_some() || index_id.is_empty() || snapshot.is_empty() {
            return None;
        }
        Some(Self {
            index_id,
            snapshot,
            state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_reads_back_as_written_and_nothing_else_is_one() {
        for state in [
            LandingState::Landed { generation: 7 },
            LandingState::Pending {
                base: 7,
                from: "p-1".into(),
            },
        ] {
            let record = LandingRecord {
                index_id: "IDX".into(),
                snapshot: "s-2".into(),
                state,
            };
            assert_eq!(LandingRecord::parse(&record.encode()), Some(record));
        }
        for bad in [
            &b""[..],
            b"stock-landing 2\nindex a\nsnapshot b\nlanded 1\n",
            b"stock-landing 1\nindex a\nsnapshot b\nlanded x\n",
            b"stock-landing 1\nindex a\nsnapshot b\npending 1\n",
            b"stock-landing 1\nindex \nsnapshot b\nlanded 1\n",
            b"stock-landing 1\nindex a\nsnapshot b\nlanded 1\nmore\n",
        ] {
            assert_eq!(LandingRecord::parse(bad), None);
        }
    }
}
