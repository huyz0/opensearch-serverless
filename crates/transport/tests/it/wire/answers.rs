//! A large answer's copies are reserved from the transport pool until sent,
//! and refused busy when the pool cannot take them; a small one is not.

use std::sync::Arc;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_transport::client::{CallError, Client, ClientConfig};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::Output;

use crate::wire::support::*;

/// Answers `n` bytes.
struct Big(usize);

impl Handler for Big {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        out.bytes(&vec![7u8; self.0])
            .map_err(|_| RemoteException::status("too big", "INTERNAL_SERVER_ERROR"))
    }
}

fn pool(bytes: usize) -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(64 * MIB)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

#[test]
fn a_large_answer_is_reserved_until_sent_and_refused_busy_past_the_pool() {
    let server_pool = pool(12 * MIB);
    let mut config = config();
    config.max_frame_bytes = 16 * MIB;
    let server = serve(
        config,
        &server_pool,
        handlers(vec![
            ("test:fits", Arc::new(Big(5 * MIB)) as Arc<dyn Handler>),
            ("test:over", Arc::new(Big(7 * MIB))),
            ("test:small", Arc::new(Big(3 * MIB))),
        ]),
    );
    let client = Client::new(ClientConfig::default(), budget());
    let peer = peer(&server);
    let answer = client
        .call(&peer, call("test:fits", false, 10_000), |_| Ok(()))
        .unwrap();
    assert_eq!(answer.message().len(), 5 * MIB);
    match client.call(&peer, call("test:over", false, 10_000), |_| Ok(())) {
        Err(CallError::Remote(e)) => assert_eq!(e.http_status(), 429),
        other => panic!("{:?}", other.map(|a| a.message().len())),
    }
    // Nothing stays reserved once answered.
    assert!(eventually(|| server_pool.in_use(Pool::Transport) == 0));

    // An answer under the reserved size is bounded by the workers alone.
    let tiny = pool(MIB);
    let mut config = crate::wire::support::config();
    config.max_frame_bytes = 16 * MIB;
    let server = serve(
        config,
        &tiny,
        handlers(vec![(
            "test:small",
            Arc::new(Big(3 * MIB)) as Arc<dyn Handler>,
        )]),
    );
    let peer = crate::wire::support::peer(&server);
    let answer = client
        .call(&peer, call("test:small", false, 10_000), |_| Ok(()))
        .unwrap();
    assert_eq!(answer.message().len(), 3 * MIB);
}
