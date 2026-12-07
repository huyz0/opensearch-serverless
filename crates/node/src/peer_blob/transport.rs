//! [`BlobPeer`] over the signed node transport.

use oss_blob::BlobResult;
use oss_transport::actions::blob::{BLOB_READ_ACTION, BlobReadRequest, BlobReadResponse};

use super::{BLOB_READ_TIMEOUT, BlobPeer, deliver};
use crate::push_link::Leases;
use crate::warm_join::TransportPeer;

impl<L: Leases> BlobPeer for TransportPeer<L> {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        let mut result = None;
        let called = self.call_with(
            BLOB_READ_ACTION,
            BLOB_READ_TIMEOUT,
            |out| ask.write(out),
            |reply| result = Some(deliver(Some(reply), ask.len, answer)),
        );
        match (called, result) {
            (Some(()), Some(delivered)) => delivered,
            _ => deliver(None, ask.len, answer),
        }
    }
}
