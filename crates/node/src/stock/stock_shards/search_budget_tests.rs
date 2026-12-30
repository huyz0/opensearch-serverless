//! A search held to the query pool it is given.

use super::search::tests::{MAPPING, member, run, source, state, write};
use super::search::{QUERY_BYTES, query_budget};

#[test]
fn a_search_with_no_room_in_the_query_pool_is_refused_until_it_has_room() {
    let member = member("stock-search-budget", state(MAPPING, &[]));
    write(&member, &[("1", 1, "a"), ("2", 2, "b")]);
    member.stock.share_budget(query_budget(1));
    let refused = run(&member, &source(None, 10)).err().unwrap();
    assert_eq!(
        refused.message.as_deref(),
        Some("the query pool is full"),
        "{refused:?}"
    );
    // Given room again, the same search runs.
    member.stock.share_budget(query_budget(QUERY_BYTES));
    assert!(run(&member, &source(None, 10)).is_ok());
}
