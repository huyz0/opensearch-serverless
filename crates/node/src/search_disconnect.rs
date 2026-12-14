//! The sweep that cancels a running search whose client went
//! (`docs/specs/search-tasks`): one thread a node, waking once a pass, and a
//! peek of the connection of each search that has run past the interval.

use std::sync::{Arc, Weak};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting};

use super::LiveTable;
use crate::search::SearchService;

/// `serverless.search.cancel_on_disconnect`: cancel a running search whose
/// client closed its connection. Dynamic.
pub const CANCEL_ON_DISCONNECT: BoolSetting = BoolSetting::new(
    "serverless.search.cancel_on_disconnect",
    false,
    Scope::Node,
    "Cancel a running _search or _msearch once its client has closed its connection; a client \
     that half-closes after sending counts as closed.",
)
.dynamic();

/// `serverless.search.disconnect_check_millis`: how often the node looks for
/// searches whose client went, and how long a search runs before it is looked
/// at. Dynamic.
pub const DISCONNECT_CHECK_MILLIS: IntSetting = IntSetting::new(
    "serverless.search.disconnect_check_millis",
    500,
    50,
    60_000,
    Scope::Node,
    "The interval, in milliseconds, between looks at the running searches for one whose client \
     closed its connection; a search shorter than it is never looked at.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    CANCEL_ON_DISCONNECT.setting(),
    DISCONNECT_CHECK_MILLIS.setting(),
];

/// How long the sweep sleeps while it is switched off before it reads the
/// setting again.
const OFF_PASS: Duration = Duration::from_secs(1);

impl<S: BlobStore + 'static> SearchService<S> {
    /// `(on, interval in milliseconds)` as the settings give them now.
    fn disconnect_settings(&self) -> (bool, u64) {
        (
            self.node_bool(&CANCEL_ON_DISCONNECT),
            u64::try_from(self.node_int(&DISCONNECT_CHECK_MILLIS)).unwrap_or(500),
        )
    }
}

/// Starts the node's sweep for `service`'s table; it ends when the service
/// is dropped.
pub(in crate::search) fn start<S: BlobStore + 'static>(service: &Arc<SearchService<S>>) {
    let table = Arc::downgrade(&service.live);
    let service = Arc::downgrade(service);
    // A node that cannot start the thread runs without the sweep.
    let _ = std::thread::Builder::new()
        .name("search-disconnect".to_owned())
        .spawn(move || run(&table, &|| Some(service.upgrade()?.disconnect_settings())));
}

fn run(table: &Weak<LiveTable>, settings: &dyn Fn() -> Option<(bool, u64)>) {
    loop {
        let Some((on, every)) = settings() else {
            return;
        };
        std::thread::sleep(if on {
            Duration::from_millis(every)
        } else {
            OFF_PASS
        });
        if !on {
            continue;
        }
        let Some(table) = table.upgrade() else {
            return;
        };
        table.sweep(Duration::from_millis(every));
    }
}
