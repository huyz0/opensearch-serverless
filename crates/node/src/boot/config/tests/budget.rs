//! How the node's memory is split into pools, on a serverless node and
//! on a stock member.

use super::super::NodeConfig;
use super::{FS, lookup};

#[test]
fn the_pools_fit_and_every_pool_is_given_bytes() {
    use oss_mem::Pool;
    let c = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    let b = c.budget().expect("fits");
    let sum: usize = Pool::ALL.iter().map(|p| b.pool(*p)).sum();
    assert!(sum <= c.memory_bytes);
    assert!(
        Pool::ALL
            .iter()
            .filter(|p| !matches!(p, Pool::Extensions | Pool::Models | Pool::WriterShards))
            .all(|p| b.pool(*p) > 0)
    );
    assert_eq!(
        b.pool(Pool::WriterShards),
        0,
        "a serverless writer only counts"
    );
    let member = c.member_budget().expect("fits");
    let sum: usize = Pool::ALL.iter().map(|p| member.pool(*p)).sum();
    assert!(sum <= c.memory_bytes);
    assert_eq!(member.pool(Pool::WriterShards), c.memory_bytes / 100 * 15);
    for kept in [
        Pool::QueryExecution,
        Pool::PageCache,
        Pool::OpenIndexes,
        Pool::WriteBuffers,
    ] {
        assert_eq!(
            member.pool(kept),
            b.pool(kept),
            "{kept} keeps its share on a member"
        );
    }
    assert_eq!(
        b.pool(Pool::Extensions),
        0,
        "no extensions pool unless asked"
    );
    assert_eq!(b.pool(Pool::OpenIndexes), c.memory_bytes / 100 * 20);
}
