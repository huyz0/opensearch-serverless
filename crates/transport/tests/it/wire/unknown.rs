//! A server's handler of the actions no other handler serves.

use std::sync::Arc;

use oss_transport::client::{Client, ClientConfig};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request, Unknown};
use oss_transport::stream::Output;

use crate::wire::support::*;

/// Names the action it was sent.
struct Named;

impl Handler for Named {
    fn handle(&self, request: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        Err(RemoteException::status(
            request.action,
            "SERVICE_UNAVAILABLE",
        ))
    }
}

#[test]
fn an_unknown_action_goes_to_the_unknown_handler_and_a_known_one_to_its_own() {
    let budget = budget();
    let mut config = config();
    config.unknown = Some(Unknown(Arc::new(Named)));
    let server = serve(config, &budget, handlers(vec![]));
    let client = Client::new(ClientConfig::default(), budget.clone());
    let failure = remote(
        client
            .call(&peer(&server), call("test:missing", false, 5_000), |_| {
                Ok(())
            })
            .map(|a| a.message().to_vec()),
    );
    assert_eq!(failure.root().message.as_deref(), Some("test:missing"));
    assert_eq!(echo(&client, &peer(&server), b"x", false).unwrap(), b"x");
    assert_eq!(format!("{:?}", Unknown(Arc::new(Named))), "Unknown");
}
