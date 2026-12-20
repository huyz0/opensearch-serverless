//! Several replica messages to one peer in one call: a lane's sender takes
//! what queued while its last call was out, so a group's rate is not one
//! message a round trip. A batch starts with a byte no single message
//! starts with, so a receiver that does not know batches refuses one
//! rather than misreading it.

/// The first byte of a batch, reserved where message tags are defined.
pub(super) use oss_state::wire::BATCH_TAG;
/// The most messages one call carries.
pub(super) const MAX_BATCH: usize = 64;
/// The most bytes of messages one call carries; a single larger message
/// goes alone.
pub(super) const MAX_BATCH_BYTES: usize = 1 << 20;

/// The body carrying `bodies`: the one message itself, or a batch.
pub(super) fn encode(mut bodies: Vec<Vec<u8>>) -> Vec<u8> {
    if bodies.len() == 1 {
        return bodies.pop().unwrap_or_default();
    }
    let size: usize = bodies.iter().map(|b| b.len().saturating_add(4)).sum();
    // ALLOC: the queued messages it carries, at most MAX_BATCH_BYTES plus
    // four bytes each.
    let mut out = Vec::with_capacity(size.saturating_add(3));
    out.push(BATCH_TAG);
    let count = u16::try_from(bodies.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&count.to_le_bytes());
    for body in bodies.iter().take(usize::from(count)) {
        let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(body);
    }
    out
}

/// The messages `body` carries, in order; `None` if a batch is damaged or
/// carries more than [`MAX_BATCH`].
pub(crate) fn decode(body: &[u8]) -> Option<Vec<&[u8]>> {
    let Some((&BATCH_TAG, rest)) = body.split_first() else {
        return Some(vec![body]);
    };
    let (count, mut rest) = rest.split_first_chunk::<2>()?;
    let count = usize::from(u16::from_le_bytes(*count));
    if count > MAX_BATCH {
        return None;
    }
    // ALLOC: at most MAX_BATCH slices.
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let (len, after) = rest.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_le_bytes(*len)).ok()?;
        if len > after.len() {
            return None;
        }
        let (one, after) = after.split_at(len);
        out.push(one);
        rest = after;
    }
    rest.is_empty().then_some(out)
}

/// The replica messages `body` carries, in order; `None` if any is
/// damaged.
pub(crate) fn messages(body: &[u8]) -> Option<Vec<oss_state::Msg>> {
    decode(body)?
        .into_iter()
        .map(oss_state::wire::decode_msg)
        .collect()
}

/// Takes from `queue` what one call carries: the first message, then as
/// many after it as fit [`MAX_BATCH`] and [`MAX_BATCH_BYTES`].
pub(super) fn take(queue: &mut std::collections::VecDeque<Vec<u8>>) -> Vec<Vec<u8>> {
    let Some(first) = queue.pop_front() else {
        return Vec::new();
    };
    let mut bytes = first.len();
    // ALLOC: at most MAX_BATCH messages, moved from the queue.
    let mut out = vec![first];
    while out.len() < MAX_BATCH {
        let Some(next) = queue.front() else {
            break;
        };
        let after = bytes.saturating_add(next.len());
        if after > MAX_BATCH_BYTES {
            break;
        }
        bytes = after;
        if let Some(next) = queue.pop_front() {
            out.push(next);
        }
    }
    out
}

#[cfg(test)]
#[path = "batch_tests.rs"]
mod tests;
