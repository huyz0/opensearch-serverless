//! How a store failure under a monitor or alert change answers: a full or
//! shedding register store is a 429 and an unavailable one a 503, never a
//! 400 or a 500 (docs/specs/ebs-plugin-state AC-7).

use oss_blob::BlobError;
use oss_meta::MetaError;

use super::failed;

#[test]
fn a_full_or_unavailable_register_store_asks_for_a_retry() {
    for (error, status) in [
        (BlobError::CapacityExceeded, 429),
        (BlobError::Throttled, 429),
        (BlobError::Busy, 429),
        (BlobError::Unavailable, 503),
        (BlobError::Conflict, 503),
        (BlobError::NotFound, 500),
    ] {
        assert_eq!(
            failed(&MetaError::Blob(error.clone())).status(),
            status,
            "{error:?}"
        );
    }
    assert_eq!(failed(&MetaError::Contended).status(), 503);
}
