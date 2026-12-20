//! Why a holder did not confirm a copy, and its wire code.

/// Why a holder did not confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The holder is draining and confirms no copies.
    Draining,
    /// Another process owns the holder's holdings record.
    NotOwned,
    /// The holder's own lease is not self-valid.
    NotValid,
    /// The holder has no capacity now; asking again may succeed.
    Busy,
    /// A file could not be copied.
    CopyFailed,
    /// EBS mode is off on the holder.
    Off,
    /// The holder's disk is past its watermark: ask another node.
    NoRoom,
    /// The request is from a deposed writer or for a superseded commit.
    Stale,
    /// The base is not the commit the holder holds: send the whole list.
    NeedWhole,
    /// The request waited on the holder past the asker's deadline: nothing
    /// was copied.
    Expired,
    /// No source the request named held a run of its files (answered
    /// only to a request naming sources): nothing was read from the object
    /// store.
    NoPeerCopy,
}

impl Refusal {
    pub(super) const ALL: [Self; 11] = [
        Self::Draining,
        Self::NotOwned,
        Self::NotValid,
        Self::Busy,
        Self::CopyFailed,
        Self::Off,
        Self::NoRoom,
        Self::Stale,
        Self::NeedWhole,
        Self::Expired,
        Self::NoPeerCopy,
    ];

    pub(super) fn code(self) -> u8 {
        match self {
            Self::Draining => 0,
            Self::NotOwned => 1,
            Self::NotValid => 2,
            Self::Busy => 3,
            Self::CopyFailed => 4,
            Self::Off => 5,
            Self::NoRoom => 6,
            Self::Stale => 7,
            Self::NeedWhole => 8,
            Self::Expired => 9,
            Self::NoPeerCopy => 10,
        }
    }

    pub(super) fn of(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.code() == code)
    }
}
