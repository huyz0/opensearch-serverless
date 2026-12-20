//! Restoring the state role from a backup set into an empty voter, at its
//! first boot ([ADR 0910] B4): every group of the set is downloaded,
//! checked against the set, and seeded ahead of anything the lost cluster
//! issued, into the directories the ordinary boot then opens.
//!
//! [ADR 0910]: ../../../../docs/adr/0910-the-state-role-backs-up-its-groups-to-an-object-store.md

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use oss_blob::{BlobError, ByteRange};
use oss_state::NodeId;
use oss_state::backup::{self as sets, Entry, GENERATION_SHIFT};
use oss_state::disk::{Disk, DiskFile};
use oss_state::fsdisk::FsDisk;
use oss_state::host::Host;
use oss_state::ranges::ROOT;

use super::backup::{CHUNK, Target};
use super::{ChildStarter, marker_of, write_marker};

/// What a restore wrote: the groups seeded, in the set's order.
#[derive(Debug, PartialEq, Eq)]
pub struct Restored {
    /// The set restored.
    pub set: u64,
    /// The groups seeded.
    pub groups: Vec<u64>,
}

/// Restores set `set` from `target` for voter `me` of `voters`, with the
/// root group in `dir` and each other group in `<dir>-g<id>`, then writes
/// [`restored_marker`]. Everything this voter held in those directories is
/// cleared first: the caller runs this only when neither that marker nor
/// the voter's own boot marker exists, so only a restore that never
/// finished is cleared and started over.
///
/// # Errors
/// The set is missing or does not parse, a file is missing, its length or
/// CRC differs from the set, it does not read back within `max_bytes`, or
/// a directory failed. Nothing is ever seeded empty.
pub fn restore(
    target: &Target,
    set: u64,
    dir: &Path,
    me: NodeId,
    voters: &[NodeId],
    max_bytes: usize,
) -> Result<Restored, String> {
    let manifest = target
        .set(set)?
        .ok_or_else(|| format!("backup set {set} does not exist"))?;
    if dir.join("identity").exists() {
        // Held by a process now, a directory's lock refuses a second one:
        // never cleared under a running replica.
        drop(FsDisk::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?);
    }
    clear(dir).map_err(|e| format!("clearing the state directories: {e}"))?;
    let scratch = scratch_of(dir);
    std::fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let disk = FsDisk::open(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    // Every file is fetched and checked before any is seeded, and together
    // they must tile the key space as the set's root says.
    let mut map = None;
    let mut ranges = BTreeMap::new();
    for entry in &manifest.groups {
        let loaded = fetch(target, entry, disk.as_ref(), max_bytes)?;
        if entry.group == ROOT {
            map = Some(sets::root_map(&loaded.kv));
        } else {
            ranges.insert(entry.group, loaded.kv.range().clone());
        }
    }
    let map = map.ok_or("the set has no root group")?;
    // A booted node's first range is always FIRST_RANGE: only a test
    // cluster names another, and none restores a set taken with no map.
    match sets::tiles(&map, super::FIRST_RANGE, &ranges) {
        Ok(extra) if extra.is_empty() => {}
        Ok(extra) => {
            return Err(format!(
                "the set holds groups its root does not name: {extra:?}"
            ));
        }
        Err(gap) => return Err(format!("the set does not tile the key space: {gap:?}")),
    }
    let mut groups = Vec::new();
    for entry in &manifest.groups {
        seed_one(entry, disk.as_ref(), dir, me, voters, max_bytes)?;
        groups.push(entry.group);
    }
    drop(disk);
    std::fs::remove_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    // Written last: from here a crash in the boot that follows keeps what
    // the replicas voted and wrote, and the restore is never run again.
    write_restored(dir, set).map_err(|e| format!("the restore marker: {e}"))?;
    Ok(Restored { set, groups })
}

/// `<dir>.restored`, beside the directory: this voter restored a set.
#[must_use]
pub fn restored_marker(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(".restored");
    name.into()
}

fn write_restored(dir: &Path, set: u64) -> std::io::Result<()> {
    let marker = restored_marker(dir);
    let file = std::fs::File::create(&marker)?;
    std::io::Write::write_all(&mut &file, format!("set {set}\n").as_bytes())?;
    file.sync_all()?;
    match marker.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => std::fs::File::open(parent)?.sync_all(),
        _ => Ok(()),
    }
}

// Downloads one group's file into `disk` as `g<id>` and checks it against
// the set: length, CRC, a full read within the cap, index, term, digest.
fn fetch(
    target: &Target,
    entry: &Entry,
    disk: &dyn Disk,
    max_bytes: usize,
) -> Result<oss_state::snapshot::Loaded, String> {
    let group = entry.group;
    let fail = |what: &str| format!("group {group} of the backup: {what}");
    let name = format!("g{group}");
    if disk
        .names()
        .map_err(|e| fail(&e.to_string()))?
        .contains(&name)
    {
        disk.remove(&name).map_err(|e| fail(&e.to_string()))?;
    }
    let file = disk.open(&name, true).map_err(|e| fail(&e.to_string()))?;
    download(target, entry, file.as_ref()).map_err(|e| fail(&e))?;
    load(entry, file.as_ref(), max_bytes)
}

fn load(
    entry: &Entry,
    file: &dyn DiskFile,
    max_bytes: usize,
) -> Result<oss_state::snapshot::Loaded, String> {
    let group = entry.group;
    let fail = |what: &str| format!("group {group} of the backup: {what}");
    let loaded = oss_state::snapshot::load_file(file, max_bytes, GENERATION_SHIFT)
        .ok_or_else(|| fail("the file does not read back within this node's group cap"))?;
    let m = &loaded.meta;
    if (m.index, m.term, m.digest) != (entry.index, entry.term, entry.digest) {
        return Err(fail("the file is not the snapshot the set names"));
    }
    Ok(loaded)
}

// Seeds one checked file into its group's directory.
fn seed_one(
    entry: &Entry,
    disk: &dyn Disk,
    dir: &Path,
    me: NodeId,
    voters: &[NodeId],
    max_bytes: usize,
) -> Result<(), String> {
    let group = entry.group;
    let fail = |what: &str| format!("group {group} of the backup: {what}");
    let name = format!("g{group}");
    let file = disk.open(&name, false).map_err(|e| fail(&e.to_string()))?;
    let loaded = load(entry, file.as_ref(), max_bytes)?;
    let meta =
        sets::restored_meta(&loaded.meta, voters).ok_or_else(|| fail("its index is too large"))?;
    let mut kv = loaded.kv;
    sets::restore_epoch(&mut kv, meta.index);
    drop(file);
    disk.remove(&name).map_err(|e| fail(&e.to_string()))?;
    let place = if group == ROOT {
        dir.to_path_buf()
    } else {
        ChildStarter::dir_of(dir, group)
    };
    let target_disk = FsDisk::open(&place).map_err(|e| fail(&e.to_string()))?;
    Host::seed_at(target_disk.as_ref(), me, meta, &kv).map_err(|e| fail(&format!("{e:?}")))?;
    drop(target_disk);
    if group != ROOT {
        // The child's identity exists: from here a wiped directory is
        // refused, as for a child cut by a split.
        write_marker(&marker_of(&place), me).map_err(|e| fail(&e.to_string()))?;
    }
    Ok(())
}

// Streams the object into `file`, checking its length and CRC.
fn download(target: &Target, entry: &Entry, file: &dyn DiskFile) -> Result<(), String> {
    let mut crc = crc32fast::Hasher::new();
    let mut len = 0u64;
    let mut wrote: Result<(), String> = Ok(());
    let mut buf = vec![0; CHUNK];
    let mut sink = |chunk: &[u8]| {
        len = len.saturating_add(chunk.len() as u64);
        if len > entry.len {
            return Err(BlobError::Stream(
                "the snapshot is longer than its set says",
            ));
        }
        crc.update(chunk);
        if let Err(e) = file.append(chunk) {
            wrote = Err(e.to_string());
            return Err(BlobError::Stream("the snapshot could not be written"));
        }
        Ok(())
    };
    let got = target.store.get(
        &target.key(&entry.key),
        ByteRange::Full,
        &mut buf,
        &mut sink,
    );
    wrote?;
    got.map_err(|e| format!("reading {}: {e}", entry.key))?;
    if len != entry.len || crc.finalize() != entry.crc {
        return Err("the snapshot's length or CRC differs from the set".to_owned());
    }
    file.sync().map_err(|e| e.to_string())
}

/// `<dir>.restore`, beside the directory: where downloads land.
fn scratch_of(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(".restore");
    name.into()
}

// Removes the root directory, every `<dir>-g<id>` beside it, their markers
// and the scratch directory.
fn clear(dir: &Path) -> std::io::Result<()> {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Err(std::io::Error::other("the state directory has no parent"));
    };
    let name = name.to_string_lossy().into_owned();
    let child = format!("{name}-g");
    if !parent.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        let file = entry.file_name().to_string_lossy().into_owned();
        let base = file.strip_suffix(".opened").unwrap_or(&file);
        let ours = base == name
            || base == format!("{name}.restore")
            || base
                .strip_prefix(&child)
                .is_some_and(|id| id.parse::<u64>().is_ok());
        if !ours {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}
