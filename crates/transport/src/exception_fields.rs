//! The own fields of the 3.10.0 OpenSearch exceptions that carry some, for
//! the ones a shard failure, a recovery or a transport failure raises:
//! read so the bytes after them can be found.
//!
//! Each reader follows the class's `StreamInput` constructor, and its
//! superclasses' up to `OpenSearchException`, at 3.10.0. A transport
//! exception's address and action are kept; the rest is read and dropped,
//! so an exception read here cannot be written back.

use crate::error::WireError;
use crate::exception::RemoteException;
use crate::node::{DiscoveryNode, TransportAddress};
use crate::stream::Input;

const WHAT: &str = "an exception's own fields";

/// `IllegalIndexShardStateException` and its subclasses: the shard's state
/// as a byte (`IndexShardState.id()`).
pub const SHARD_STATE: [i32; 9] = [23, 41, 45, 66, 97, 99, 114, 155, 162];
/// `ActionTransportException` and its subclasses that add nothing:
/// an optional address, an optional action.
pub const ACTION_TRANSPORT: [i32; 3] = [20, 58, 83];
/// `ConnectTransportException` and its subclasses: the action transport
/// fields, then an optional node.
pub const CONNECT_TRANSPORT: [i32; 4] = [12, 46, 84, 134];
/// `SnapshotException` and its subclasses: optional repository and
/// snapshot names.
pub const SNAPSHOT: [i32; 7] = [27, 30, 39, 69, 73, 96, 166];
/// One optional string: a node id (`FailedNodeException`, 55, 71), a
/// template name (57, 88), a timestamp (78). The repository exceptions'
/// (82, 107, 120) is read by the exception reader itself.
pub const ONE_OPTIONAL_STRING: [i32; 5] = [55, 57, 71, 78, 88];

/// Reads the own fields of exception `id`, setting `out`'s address and
/// action where it has them. False when this reader does not know them.
///
/// # Errors
///
/// As the stream reads.
pub fn read(id: i32, input: &mut Input<'_>, out: &mut RemoteException) -> Result<bool, WireError> {
    if SHARD_STATE.contains(&id) {
        input.byte(WHAT)?;
    } else if ACTION_TRANSPORT.contains(&id) || CONNECT_TRANSPORT.contains(&id) {
        if input.bool(WHAT)? {
            // ALLOC: one address per failure read.
            out.address = Some(Box::new(TransportAddress::read(input)?));
        }
        out.action = input.optional_string(WHAT)?;
        if CONNECT_TRANSPORT.contains(&id) && input.bool(WHAT)? {
            DiscoveryNode::read(input)?;
        }
    } else if SNAPSHOT.contains(&id) {
        input.optional_string(WHAT)?;
        input.optional_string(WHAT)?;
    } else if ONE_OPTIONAL_STRING.contains(&id) {
        input.optional_string(WHAT)?;
    } else {
        return read_fixed(id, input);
    }
    Ok(true)
}

/// The exceptions whose own fields are fixed numbers: parsing, recovery
/// and circuit-breaker failures.
fn read_fixed(id: i32, input: &mut Input<'_>) -> Result<bool, WireError> {
    match id {
        // ParsingException: line and column.
        40 => {
            input.int(WHAT)?;
            input.int(WHAT)?;
        }
        // RecoverFilesRecoveryException: file count, then a ByteSizeValue
        // (size as a zlong, unit as a vint).
        42 => {
            input.int(WHAT)?;
            input.zlong(WHAT)?;
            input.vint(WHAT)?;
        }
        // RecoveryEngineException: the recovery phase.
        76 => {
            input.int(WHAT)?;
        }
        // CircuitBreakingException: limit, wanted, durability (an enum).
        133 => {
            input.long(WHAT)?;
            input.long(WHAT)?;
            input.vint(WHAT)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
