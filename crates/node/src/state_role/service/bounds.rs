//! How many bytes a queued message or call holds, and whether a queue
//! takes one more.

use oss_state::wire::Request;

// Whether a queue holding `held` bytes in `count` items takes `add` more:
// within `cap`, or alone when it is empty (a message above the cap is not
// refused for ever).
pub(super) fn admits(count: usize, held: usize, add: usize, cap: usize) -> bool {
    count == 0 || held.saturating_add(add) <= cap
}

// What a query holds besides its fixed part: the keys it carries.
fn query_bytes(q: &oss_state::Query) -> usize {
    use oss_state::Query;
    let keys = match q {
        Query::Get { key } => key.len(),
        Query::List {
            prefix,
            start_after,
            ..
        }
        | Query::ListValues {
            prefix,
            start_after,
            ..
        } => prefix
            .len()
            .saturating_add(start_after.as_ref().map_or(0, String::len)),
        Query::Changes { prefix, .. } => prefix.len(),
        _ => 0,
    };
    keys.saturating_add(256)
}

// Bytes a call holds while it waits.
pub(super) fn call_bytes(request: &Request) -> usize {
    match request {
        Request::Op(op) => op.bytes(),
        Request::Query(q) => query_bytes(q),
    }
}
