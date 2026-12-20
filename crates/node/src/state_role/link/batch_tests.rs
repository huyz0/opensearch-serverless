//! Batches of replica messages: what a sender takes and how it reads back.
// ARITH: test sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::VecDeque;

use super::*;

fn queue(sizes: &[usize]) -> VecDeque<Vec<u8>> {
    sizes
        .iter()
        .enumerate()
        .map(|(i, n)| vec![u8::try_from(i % 100).expect("tag") + 1; *n])
        .collect()
}

#[test]
fn a_lone_message_goes_as_itself_and_a_batch_reads_back_in_order() {
    let one = vec![5_u8, 1, 2, 3];
    assert_eq!(encode(vec![one.clone()]), one);
    assert_eq!(decode(&one), Some(vec![one.as_slice()]));
    let bodies = vec![vec![5_u8, 9], vec![8_u8], vec![11_u8, 0, 0]];
    let body = encode(bodies.clone());
    assert_eq!(body[0], BATCH_TAG);
    let read = decode(&body).expect("batch");
    assert_eq!(read, bodies.iter().map(Vec::as_slice).collect::<Vec<_>>());
    // Nothing a single message starts with reads as a batch: tags are
    // small numbers.
    assert!(oss_state::wire::decode_msg(&body).is_none());
}

#[test]
fn a_damaged_or_oversized_batch_is_refused() {
    let body = encode(vec![vec![1_u8; 10], vec![2_u8; 10]]);
    // Cut short, one byte too many, a length past the end.
    assert!(decode(&body[..body.len() - 1]).is_none());
    let mut longer = body.clone();
    longer.push(0);
    assert!(decode(&longer).is_none());
    let mut lying = body.clone();
    lying[3] = 200;
    assert!(decode(&lying).is_none());
    // More messages than a batch may carry.
    let mut many = vec![BATCH_TAG];
    many.extend_from_slice(&u16::try_from(MAX_BATCH + 1).expect("count").to_le_bytes());
    for _ in 0..=MAX_BATCH {
        many.extend_from_slice(&0_u32.to_le_bytes());
    }
    assert!(decode(&many).is_none());
    assert!(decode(&[BATCH_TAG]).is_none());
}

#[test]
fn a_sender_takes_what_queued_up_to_the_count_and_byte_bounds() {
    let mut q = queue(&[10; 100]);
    assert_eq!(take(&mut q).len(), MAX_BATCH);
    assert_eq!(take(&mut q).len(), 100 - MAX_BATCH);
    assert!(take(&mut q).is_empty());
    // Bytes: two halves fit, a third does not.
    let half = MAX_BATCH_BYTES / 2;
    let mut q = queue(&[half, half, 1]);
    assert_eq!(take(&mut q).len(), 2);
    assert_eq!(take(&mut q).len(), 1);
    // A message past the bound goes alone, first.
    let mut q = queue(&[MAX_BATCH_BYTES + 1, 1]);
    assert_eq!(take(&mut q).len(), 1);
    assert_eq!(q.len(), 1);
}
