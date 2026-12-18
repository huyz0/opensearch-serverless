//! What an operator does to group 1's members: read them, and set the
//! wanted ones in the register the group's leader follows (`desired`). The
//! change itself is made by that leader one step at a time; this only
//! writes the wish and shows how far the group is.

use oss_state::command::Query;
use oss_state::members::Members;
use oss_state::ranges::{Groups, ROOT};
use oss_state::wire::Request;
use oss_state::{NodeId, Op, Reply};

use super::desired::{DESIRED_KEY, encode, parse};
use super::node_groups::NodeGroups;

/// Why an admin call did not complete.
#[derive(Debug, PartialEq, Eq)]
pub enum AdminError {
    /// The wanted list is not `id=node` pairs (1 to 7, ids not repeated).
    Invalid,
    /// Group 1 did not answer: no leader, or no member reached.
    Unavailable,
    /// Another write of the register won, or this one applied before a lost
    /// answer: read and try again.
    Conflict,
    /// The group refused the write.
    Refused(&'static str),
}

/// The wanted members with the generation of the register they were read at.
type Wanted = (u64, Vec<(NodeId, String)>);

/// The admin view of group 1 from this node.
pub struct StateAdmin {
    pub(super) client: NodeGroups,
    pub(super) max_groups: usize,
}

impl StateAdmin {
    /// An admin over `client`.
    #[must_use]
    pub fn new(client: NodeGroups) -> Self {
        Self {
            client,
            max_groups: 64,
        }
    }

    /// The same admin checking a pool against `max_groups` a node.
    #[must_use]
    pub fn with_max_groups(mut self, max_groups: usize) -> Self {
        self.max_groups = max_groups;
        self
    }

    pub(super) fn members(&self) -> Result<(Members, bool), AdminError> {
        match self.client.exchange(ROOT, &Request::Query(Query::Members)) {
            Some(Reply::Members(bytes)) => match bytes.split_first() {
                Some((open, rest)) => Members::decode(rest)
                    .map(|m| (m, *open == 1))
                    .ok_or(AdminError::Unavailable),
                None => Err(AdminError::Unavailable),
            },
            _ => Err(AdminError::Unavailable),
        }
    }

    pub(super) fn wanted(&self) -> Result<Option<Wanted>, AdminError> {
        let ask = Request::Query(Query::Get {
            key: DESIRED_KEY.to_owned(),
        });
        match self.client.exchange(ROOT, &ask) {
            Some(Reply::Value(None)) => Ok(None),
            Some(Reply::Value(Some((generation, bytes)))) => {
                // A register that does not parse is not "unset": writing
                // over it blind would conflict for ever.
                parse(&bytes)
                    .map(|list| Some((generation, list)))
                    .ok_or(AdminError::Unavailable)
            }
            _ => Err(AdminError::Unavailable),
        }
    }

    /// Group 1's members now and the wanted ones, as one JSON object.
    ///
    /// # Errors
    /// [`AdminError::Unavailable`] when group 1 does not answer.
    pub fn describe(&self) -> Result<String, AdminError> {
        let (members, change_open) = self.members()?;
        let wanted = self.wanted()?.map(|(_, list)| list);
        let name = |id: &NodeId| {
            members
                .names
                .get(id)
                .map_or_else(|| "null".to_owned(), |n| format!("\"{}\"", escape(n)))
        };
        let list = |ids: &std::collections::BTreeSet<NodeId>| {
            ids.iter()
                .map(|id| format!("{{\"id\":{id},\"node\":{}}}", name(id)))
                .collect::<Vec<_>>()
                .join(",")
        };
        let wanted = wanted.map_or_else(
            || "null".to_owned(),
            |l| {
                let items = l
                    .iter()
                    .map(|(id, n)| format!("{{\"id\":{id},\"node\":\"{}\"}}", escape(n)))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("[{items}]")
            },
        );
        // ALLOC: one small answer an admin call.
        Ok(format!(
            "{{\"voters\":[{}],\"learners\":[{}],\"change_in_flight\":{change_open},\"wanted\":{wanted}}}",
            list(&members.voters),
            list(&members.learners)
        ))
    }

    /// Sets the wanted members to the `id=node,...` list `text`.
    ///
    /// # Errors
    /// [`AdminError`].
    pub fn set(&self, text: &[u8]) -> Result<(), AdminError> {
        let list = parse(text).ok_or(AdminError::Invalid)?;
        // A pool id is the node's id in group 1 too.
        if let Some((_, pool)) = self.pool()?
            && super::pool::clashes(&pool, list.iter().map(|(id, n)| (*id, n.as_str())))
        {
            return Err(AdminError::Refused(
                "the list names an id or node of the pool otherwise",
            ));
        }
        let value = encode(&list);
        let rand = self.client.draw().ok_or(AdminError::Unavailable)?;
        let op = match self.wanted()? {
            None => Op::Create {
                key: DESIRED_KEY.to_owned(),
                value,
                rand,
            },
            Some((expected, _)) => Op::Swap {
                key: DESIRED_KEY.to_owned(),
                expected,
                value,
                rand,
            },
        };
        self.write(op)
    }

    // Writes a register of group 1.
    pub(super) fn write(&self, op: Op) -> Result<(), AdminError> {
        match self.client.exchange(ROOT, &Request::Op(op)) {
            Some(Reply::Swap(oss_blob::register::SwapOutcome::Applied(_))) => Ok(()),
            Some(Reply::Swap(_)) => Err(AdminError::Conflict),
            Some(Reply::Refused(why)) => Err(AdminError::Refused(why)),
            _ => Err(AdminError::Unavailable),
        }
    }
}

pub(super) fn escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '"' | '\\' => vec!['\\', c],
            c if c.is_control() => vec![' '],
            c => vec![c],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn a_name_with_quotes_slashes_and_newlines_stays_valid_json() {
        let json = format!("\"{}\"", escape("a\"b\\c\nd"));
        let parsed: String = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(parsed, "a\"b\\c d");
    }
}
