//! A lease's `node_log`: the write-log epochs a successor must fence and
//! replay, each checked as `store/NodeLogEpoch.java` checks it.

use super::NodeLogEpoch;
use super::read::int;
use crate::error::FormatError;
use crate::json::{Reader, Token};

pub(super) fn epochs(json: &mut Reader<'_>) -> Result<Vec<NodeLogEpoch>, FormatError> {
    if json.expect_token()? != Token::StartArray {
        return Err(json.error("node_log is an array"));
    }
    // ALLOC: the lease's epochs, bounded by MAX_LEASE_BYTES.
    let mut epochs = Vec::new();
    loop {
        match json.expect_token()? {
            Token::EndArray => return Ok(epochs),
            Token::StartObject => epochs.push(epoch(json)?),
            _ => return Err(json.error("a node_log entry is an object")),
        }
    }
}

fn epoch(json: &mut Reader<'_>) -> Result<NodeLogEpoch, FormatError> {
    let mut found: [Option<i64>; 3] = [None; 3];
    while let Some(field) = json.next_field()? {
        let at = match field.as_ref() {
            "epoch" => 0,
            "trim" => 1,
            "landed" => 2,
            _ => {
                json.skip_value()?;
                continue;
            }
        };
        let n = int(json)?;
        if let Some(slot) = found.get_mut(at)
            && slot.replace(n).is_some()
        {
            return Err(json.error("a node_log field is repeated"));
        }
    }
    let [epoch, trim, landed] = found;
    let Some(epoch) = epoch else {
        return Err(json.error("a node_log entry has no epoch"));
    };
    let (trim, landed) = (trim.unwrap_or(0), landed.unwrap_or(0));
    if epoch < 0 || trim < 0 || landed < 0 {
        return Err(json.error("a node_log entry's numbers are not negative"));
    }
    Ok(NodeLogEpoch {
        epoch,
        trim,
        landed,
    })
}
