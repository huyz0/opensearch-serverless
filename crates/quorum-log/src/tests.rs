//! Tests of the replica (`#[cfg(test)]`): requests, crash durability,
//! opening, group commit, segments and forgetting, over the modelled `MemDisk`.

use crate::decide::{ReadEnd, ReadRange};
use crate::error::Refusal;
use crate::mem_disk::MemDisk;
use crate::replica::{Append, QuorumReplica, Recover};

mod crash;
mod forget;
mod group;
mod jump;
mod open;
mod requests;
mod run;
mod segments;

/// A replica over `disk`, segments rolling past `segment`.
fn replica(disk: &MemDisk, segment: u64) -> QuorumReplica {
    QuorumReplica::open_segments(Box::new(disk.clone()), segment).expect("opens")
}

/// The default test replica: segments of 1 MiB.
fn fresh() -> (MemDisk, QuorumReplica) {
    let disk = MemDisk::default();
    let r = replica(&disk, 1 << 20);
    (disk, r)
}

fn frame(epoch: u64, o: u64) -> Vec<u8> {
    format!("frame e{epoch} o{o}").into_bytes()
}

/// Appends ordinal `o` of `epoch` with `lac = o - 1` and no trim.
fn put(r: &QuorumReplica, writer: &str, epoch: u64, start: u64, o: u64) -> Result<(), Refusal> {
    put_with(
        r,
        writer,
        epoch,
        start,
        o,
        o.checked_sub(1),
        0,
        &frame(epoch, o),
    )
}

#[allow(clippy::too_many_arguments)]
fn put_with(
    r: &QuorumReplica,
    writer: &str,
    epoch: u64,
    start: u64,
    ordinal: u64,
    lac: Option<u64>,
    trim: u64,
    bytes: &[u8],
) -> Result<(), Refusal> {
    r.append(&Append {
        writer,
        epoch,
        incarnation: r.incarnation(),
        start,
        ordinal,
        lac,
        trim,
        bytes,
    })
}

fn recover(
    r: &QuorumReplica,
    writer: &str,
    epoch: u64,
    start: u64,
    ordinal: u64,
    bytes: &[u8],
) -> Result<(), Refusal> {
    r.recover(&Recover {
        writer,
        epoch,
        incarnation: r.incarnation(),
        start,
        ordinal,
        bytes,
    })
}

/// Entries read, with why the read stopped.
type Read = (Vec<(u64, Vec<u8>)>, ReadEnd);

/// Reads `[from, to]` of a sealed epoch whole.
fn read(r: &QuorumReplica, writer: &str, epoch: u64, from: u64, to: u64) -> Result<Read, Refusal> {
    let mut buf = Vec::new();
    let range = ReadRange {
        writer,
        epoch,
        from,
        to,
        max_bytes: usize::MAX,
        headers: false,
    };
    let answer = r.read(&range, &mut buf)?;
    let entries = answer
        .entries
        .into_iter()
        .map(|(o, at)| (o, buf[at].to_vec()))
        .collect();
    Ok((entries, answer.end))
}
