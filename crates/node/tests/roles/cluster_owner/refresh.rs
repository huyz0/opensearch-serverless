use super::*;

use oss_node::writer::RefreshFailure;
use oss_transport::client::CallError;
use oss_transport::exception::RemoteException;

fn remote(status: &str, message: &str) -> ForwardError {
    ForwardError::Failed(CallError::Remote(RemoteException {
        kind: None,
        message: Some(message.to_owned()),
        cause: None,
        status: Some(status.to_owned()),
        action: None,
        address: None,
        set_on: None,
        complete: true,
    }))
}

#[test]
fn the_refresh_forwarder_distinguishes_transport_availability_from_operation_failure() {
    let fault: [(fn() -> ForwardError, bool); 4] = [
        (|| ForwardError::Failed(CallError::Refused), true),
        (
            || {
                remote(
                    "SERVICE_UNAVAILABLE",
                    "the shard is retiring [serverless:not_owner]",
                )
            },
            true,
        ),
        (
            || remote("SERVICE_UNAVAILABLE", "the store could not publish"),
            false,
        ),
        (|| ForwardError::BadAnswer, false),
    ];
    for (response, unavailable) in fault {
        let sender = fake(Answer::Fail(response));
        let routes = routes(fleet(), &sender, "n1");
        let result = routes.refresh_remote_outcome("n2", &info(), 0);
        assert_eq!(
            matches!(result, Err(RefreshFailure::Unavailable(_))),
            unavailable
        );
        assert!(result.is_err(), "{result:?}");
        let sent = sender.seen.lock().expect("sent calls");
        assert_eq!(sent.len(), 1);
        assert!(sent[0].1.refresh);
        assert!(sent[0].1.operations.is_empty());
    }
}
