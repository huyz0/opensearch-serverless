//! Which queue a request waits on: a lane serving its action and a request
//! header it carries, else a lane serving its action, else the shared
//! workers' queue.

use std::collections::HashMap;
use std::io;

use super::Lane;
use crate::frame::VariableHeader;

/// The lanes by action, as indexes past the shared queue's 0.
pub(super) struct Lanes {
    by_action: HashMap<String, usize>,
    /// Lanes taking an action's requests that carry a header and value.
    by_header: Vec<(String, (String, String), usize)>,
}

impl Lanes {
    /// The lanes of `lanes`, in order.
    ///
    /// # Errors
    ///
    /// A lane with no worker or queue, or an action served twice alike.
    pub(super) fn new(lanes: &[Lane]) -> io::Result<Self> {
        // ALLOC: one entry an action a lane serves, set at start.
        let mut by_action = HashMap::new();
        // ALLOC: one entry an action a header lane serves, set at start.
        let mut by_header = Vec::new();
        for (i, lane) in lanes.iter().enumerate() {
            if lane.queue == 0 || lane.workers == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a transport lane needs a worker and a queue",
                ));
            }
            let at = i.saturating_add(1);
            for action in &lane.actions {
                let twice = match &lane.header {
                    None => by_action.insert(action.clone(), at).is_some(),
                    Some(header) => {
                        let seen = by_header.iter().any(|(a, h, _)| a == action && h == header);
                        // ALLOC: as above.
                        by_header.push((action.clone(), header.clone(), at));
                        seen
                    }
                };
                if twice {
                    // ALLOC: one message, refusing to start.
                    let message = format!("{action} is in two transport lanes");
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
                }
            }
        }
        Ok(Self {
            by_action,
            by_header,
        })
    }

    /// The queue a request for `action` with `variable` waits on.
    pub(super) fn of(&self, action: &str, variable: &VariableHeader) -> usize {
        self.by_header
            .iter()
            .find(|(a, (key, value), _)| a == action && last(variable, key) == Some(value))
            .map(|(_, _, at)| *at)
            .or_else(|| self.by_action.get(action).copied())
            .unwrap_or(0)
    }
}

/// The name of pool `pool`'s threads: the shared workers are pool 0, the
/// handshake's lane `handshake`, and each other lane its index.
pub(super) fn thread_name(pool: usize, handshake: usize) -> String {
    match pool {
        // ALLOC: one thread name a pool, set at start.
        0 => "transport-worker".to_owned(),
        // ALLOC: as above.
        lane if lane == handshake => "transport-handshake".to_owned(),
        // ALLOC: as above.
        lane => format!("transport-lane-{lane}"),
    }
}

/// The last value of the request header `key`: the one the MAC's digest of
/// the headers keeps when a header repeats.
fn last<'a>(variable: &'a VariableHeader, key: &str) -> Option<&'a str> {
    variable
        .request_headers
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(header: Option<(&str, &str)>) -> Lane {
        Lane {
            actions: vec!["a".to_owned()],
            workers: 1,
            queue: 1,
            header: header.map(|(k, v)| (k.to_owned(), v.to_owned())),
        }
    }

    fn request(headers: &[(&str, &str)]) -> VariableHeader {
        VariableHeader {
            request_headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            action: "a".to_owned(),
            ..VariableHeader::default()
        }
    }

    #[test]
    fn each_pool_names_its_threads() {
        assert_eq!(thread_name(0, 3), "transport-worker");
        assert_eq!(thread_name(1, 3), "transport-lane-1");
        assert_eq!(thread_name(2, 3), "transport-lane-2");
        assert_eq!(thread_name(3, 3), "transport-handshake");
    }

    #[test]
    fn a_request_goes_by_its_header_then_its_action_and_a_repeated_header_by_its_last_value() {
        let lanes = Lanes::new(&[lane(None), lane(Some(("lane", "bulk")))]).expect("lanes");
        assert_eq!(lanes.of("a", &request(&[])), 1);
        assert_eq!(lanes.of("a", &request(&[("lane", "bulk")])), 2);
        assert_eq!(lanes.of("a", &request(&[("lane", "other")])), 1);
        assert_eq!(lanes.of("b", &request(&[("lane", "bulk")])), 0);
        // The MAC's digest keeps a repeated header's last value: so does the route.
        assert_eq!(
            lanes.of("a", &request(&[("lane", "x"), ("lane", "bulk")])),
            2
        );
        assert_eq!(
            lanes.of("a", &request(&[("lane", "bulk"), ("lane", "x")])),
            1
        );
    }
}
