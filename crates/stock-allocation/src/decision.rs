//! `Decision`: what a decider answers, alone or as the answers of many.
//!
//! Ported from `routing/allocation/decider/Decision.java` at 3.10.0.
//! Java tells its shared `YES`/`NO`/`ALWAYS` constants apart by identity;
//! here a decision without a label is such a constant, and `ALWAYS` is
//! its own variant, never kept in a composite.

/// `Decision.Type`, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// No.
    No,
    /// Not now.
    Throttle,
    /// Yes.
    Yes,
}

impl Kind {
    /// `Type.higherThan`: yes over throttle over no.
    pub fn higher_than(self, other: Kind) -> bool {
        match self {
            Kind::No => false,
            Kind::Throttle => other == Kind::No,
            Kind::Yes => other != Kind::Yes,
        }
    }

    /// The Java name.
    pub fn name(self) -> &'static str {
        match self {
            Kind::No => "NO",
            Kind::Throttle => "THROTTLE",
            Kind::Yes => "YES",
        }
    }
}

/// A decider's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// `Decision.ALWAYS`: yes, and never kept by a composite.
    Always,
    /// One decider's answer; label and explanation only when debugging.
    Single {
        /// The type.
        kind: Kind,
        /// The decider's name.
        label: Option<&'static str>,
        /// Why, in Java's words.
        explanation: Option<String>,
    },
    /// `Decision.Multi`: the kept answers of several deciders.
    Multi(Vec<Decision>),
}

impl Decision {
    /// `Decision.YES`.
    pub const YES: Decision = Decision::Single {
        kind: Kind::Yes,
        label: None,
        explanation: None,
    };
    /// `Decision.NO`.
    pub const NO: Decision = Decision::Single {
        kind: Kind::No,
        label: None,
        explanation: None,
    };
    /// `Decision.THROTTLE`.
    pub const THROTTLE: Decision = Decision::Single {
        kind: Kind::Throttle,
        label: None,
        explanation: None,
    };

    /// The type; a composite's is its lowest answer, yes when empty.
    pub fn kind(&self) -> Kind {
        match self {
            Decision::Always => Kind::Yes,
            Decision::Single { kind, .. } => *kind,
            Decision::Multi(parts) => {
                let mut kind = Kind::Yes;
                for part in parts {
                    let next = part.kind();
                    if kind.higher_than(next) {
                        kind = next;
                    }
                }
                kind
            }
        }
    }

    /// Whether this is the bare `NO` constant, which ends a composite
    /// when nobody debugs.
    pub(crate) fn is_bare_no(&self) -> bool {
        *self == Decision::NO
    }

    /// The decider's name, for a single answer.
    pub fn label(&self) -> Option<&'static str> {
        match self {
            Decision::Single { label, .. } => *label,
            _ => None,
        }
    }

    /// The explanation, for a single answer.
    pub fn explanation(&self) -> Option<&str> {
        match self {
            Decision::Single { explanation, .. } => explanation.as_deref(),
            _ => None,
        }
    }

    /// The answers a composite kept, or this one alone.
    pub fn parts(&self) -> Vec<&Decision> {
        match self {
            Decision::Multi(parts) => parts.iter().collect(),
            other => vec![other],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_composite_is_its_lowest_answer() {
        assert_eq!(Decision::Multi(Vec::new()).kind(), Kind::Yes);
        let mixed = Decision::Multi(vec![Decision::YES, Decision::THROTTLE, Decision::YES]);
        assert_eq!(mixed.kind(), Kind::Throttle);
        let no = Decision::Multi(vec![Decision::THROTTLE, Decision::NO]);
        assert_eq!(no.kind(), Kind::No);
        assert!(Kind::Yes.higher_than(Kind::Throttle) && !Kind::No.higher_than(Kind::Yes));
        assert!(!Kind::Yes.higher_than(Kind::Yes) && Kind::Throttle.higher_than(Kind::No));
        assert_eq!(Decision::Always.kind(), Kind::Yes);
        assert_eq!(no.parts().len(), 2);
        assert_eq!(Decision::YES.parts().len(), 1);
        assert!(Decision::NO.is_bare_no() && Decision::NO.label().is_none());
        assert_eq!(Kind::Throttle.name(), "THROTTLE");
    }
}
