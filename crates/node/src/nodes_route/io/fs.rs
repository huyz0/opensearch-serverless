//! The `fs` section: capacity from `statvfs` of each directory, the mount
//! it is on from `/proc/self/mountinfo`, and the block device's counters
//! from `/proc/diskstats` where the kernel names one. A reading that
//! cannot be made is left out or zero, never an error: a monitoring answer
//! is drawn with what there is.

use std::io::Write;
use std::path::Path;

use oss_rest::write_json_str;

use crate::proc_stats::read_small;

/// One directory's file system.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Volume {
    pub(crate) path: String,
    pub(crate) mount: String,
    pub(crate) fs_type: String,
    pub(crate) total: u64,
    pub(crate) free: u64,
    pub(crate) available: u64,
    /// The device's number, `major:minor`, when known.
    pub(crate) device: Option<(u32, u32)>,
    /// The file system's id from `statvfs`, to tell two directories apart when no mount is known.
    pub(crate) fsid: u64,
}

/// One block device's counters, in stock's units.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Disk {
    pub(crate) name: String,
    pub(crate) reads: u64,
    pub(crate) writes: u64,
    pub(crate) read_kb: u64,
    pub(crate) write_kb: u64,
    pub(crate) read_ms: u64,
    pub(crate) write_ms: u64,
    pub(crate) queue: u64,
    pub(crate) io_ms: u64,
}

/// A mount from `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
    pub(crate) point: String,
    pub(crate) fs_type: String,
    pub(crate) device: (u32, u32),
}

/// Decodes the `\040`-style octal escapes `mountinfo` writes.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let octal = bytes
            .get(i.saturating_add(1)..i.saturating_add(4))
            .filter(|_| b == b'\\')
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        if let Some(v) = octal {
            out.push(v);
            i = i.saturating_add(4);
        } else {
            out.push(b);
            i = i.saturating_add(1);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mounts `mountinfo` lists.
pub(crate) fn parse_mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (head, tail) = line.split_once(" - ")?;
            let mut h = head.split(' ');
            let device = h.nth(2)?;
            let point = h.nth(1)?;
            let (major, minor) = device.split_once(':')?;
            Some(Mount {
                point: unescape(point),
                fs_type: tail.split(' ').next()?.to_owned(),
                device: (major.parse().ok()?, minor.parse().ok()?),
            })
        })
        .collect()
}

/// The disks `/proc/diskstats` lists, with their device numbers.
pub(crate) fn parse_disks(text: &str) -> Vec<((u32, u32), Disk)> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok());
            let disk = Disk {
                name: (*f.get(2)?).to_owned(),
                reads: n(3)?,
                read_kb: n(5)?.checked_div(2)?,
                read_ms: n(6)?,
                writes: n(7)?,
                write_kb: n(9)?.checked_div(2)?,
                write_ms: n(10)?,
                queue: n(13)?,
                io_ms: n(12)?,
            };
            let device = (f.first()?.parse().ok()?, f.get(1)?.parse().ok()?);
            Some((device, disk))
        })
        .collect()
}

/// The mount `path` is on: the one whose point is its longest prefix.
fn mount_of<'a>(path: &Path, mounts: &'a [Mount]) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.len())
}

/// The volume `path` is on, read now.
#[cfg(unix)]
fn volume(path: &Path, mounts: &[Mount]) -> Option<Volume> {
    let canonical = std::fs::canonicalize(path).ok()?;
    let stat = rustix::fs::statvfs(&canonical).ok()?;
    let unit = stat.f_frsize;
    let mount = mount_of(&canonical, mounts);
    Some(Volume {
        path: path.to_string_lossy().into_owned(),
        mount: mount.map(|m| m.point.clone()).unwrap_or_default(),
        fs_type: mount.map(|m| m.fs_type.clone()).unwrap_or_default(),
        total: stat.f_blocks.saturating_mul(unit),
        free: stat.f_bfree.saturating_mul(unit),
        available: stat.f_bavail.saturating_mul(unit),
        device: mount.map(|m| m.device),
        fsid: stat.f_fsid,
    })
}

#[cfg(not(unix))]
fn volume(_: &Path, _: &[Mount]) -> Option<Volume> {
    None
}

/// What the node's directories and their devices read now.
pub(crate) struct Reading {
    pub(crate) volumes: Vec<Volume>,
    pub(crate) disks: Vec<Disk>,
}

/// Reads `paths`' volumes (one per distinct mount) and their devices.
pub(crate) fn read(paths: &[std::path::PathBuf]) -> Reading {
    let mounts = parse_mounts(&read_small("/proc/self/mountinfo"));
    let mut volumes: Vec<Volume> = Vec::new();
    for path in paths {
        if let Some(v) = volume(path, &mounts)
            && !volumes.iter().any(|seen| {
                seen.mount == v.mount && !v.mount.is_empty() || seen.fsid == v.fsid && v.fsid != 0
            })
        {
            // ALLOC: one volume per configured directory.
            volumes.push(v);
        }
    }
    let all = parse_disks(&read_small("/proc/diskstats"));
    let mut disks: Vec<Disk> = Vec::new();
    for v in &volumes {
        let found = v.device.and_then(|d| all.iter().find(|(n, _)| *n == d));
        if let Some((_, disk)) = found
            && !disks.iter().any(|d| d.name == disk.name)
        {
            disks.push(disk.clone());
        }
    }
    Reading { volumes, disks }
}

/// Writes the section's object for `reading`, at `now` milliseconds.
pub(crate) fn write(out: &mut Vec<u8>, reading: &Reading, now: i64) -> std::io::Result<()> {
    let sum = |f: fn(&Volume) -> u64| {
        reading
            .volumes
            .iter()
            .map(f)
            .fold(0u64, u64::saturating_add)
    };
    write!(
        out,
        "{{\"timestamp\":{now},\"total\":{{\"total_in_bytes\":{},\"free_in_bytes\":{},\"available_in_bytes\":{}}},\"data\":[",
        sum(|v| v.total),
        sum(|v| v.free),
        sum(|v| v.available)
    )?;
    for (i, v) in reading.volumes.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.write_all(b"{\"path\":")?;
        write_json_str(&mut *out, &v.path)?;
        out.write_all(b",\"mount\":")?;
        write_json_str(&mut *out, &v.mount)?;
        out.write_all(b",\"type\":")?;
        write_json_str(&mut *out, &v.fs_type)?;
        write!(
            out,
            ",\"total_in_bytes\":{},\"free_in_bytes\":{},\"available_in_bytes\":{}}}",
            v.total, v.free, v.available
        )?;
    }
    out.write_all(b"],\"io_stats\":{")?;
    if !reading.disks.is_empty() {
        out.write_all(b"\"devices\":[")?;
        for (i, d) in reading.disks.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.write_all(b"{\"device_name\":")?;
            write_json_str(&mut *out, &d.name)?;
            write!(
                out,
                ",\"operations\":{},\"read_operations\":{},\"write_operations\":{},\"read_kilobytes\":{},\"write_kilobytes\":{},\"read_time\":{},\"write_time\":{},\"queue_size\":{},\"io_time_in_millis\":{}}}",
                d.reads.saturating_add(d.writes),
                d.reads,
                d.writes,
                d.read_kb,
                d.write_kb,
                d.read_ms,
                d.write_ms,
                d.queue,
                d.io_ms
            )?;
        }
        out.write_all(b"],")?;
    }
    let tot = |f: fn(&Disk) -> u64| reading.disks.iter().map(f).fold(0u64, u64::saturating_add);
    write!(
        out,
        "\"total\":{{\"operations\":{},\"read_operations\":{},\"write_operations\":{},\"read_kilobytes\":{},\"write_kilobytes\":{},\"read_time\":{},\"write_time\":{},\"queue_size\":{},\"io_time_in_millis\":{}}}}}}}",
        tot(|d| d.reads.saturating_add(d.writes)),
        tot(|d| d.reads),
        tot(|d| d.writes),
        tot(|d| d.read_kb),
        tot(|d| d.write_kb),
        tot(|d| d.read_ms),
        tot(|d| d.write_ms),
        tot(|d| d.queue),
        tot(|d| d.io_ms)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
        40 22 8:17 / /mnt/data\\040disk rw - xfs /dev/sdb1 rw\n\
        41 22 0:30 / /proc rw - proc proc rw\n";
    const DISKS: &str = "   8       1 sda1 100 5 2000 30 200 7 4000 60 0 90 120\n\
        8 17 sdb1 10 0 64 3 20 0 128 6 0 9 12\n";

    #[test]
    fn mountinfo_gives_point_type_and_device_with_escapes_decoded() {
        let m = parse_mounts(MOUNTS);
        assert_eq!(m.len(), 3);
        assert_eq!(
            m[1],
            Mount {
                point: "/mnt/data disk".into(),
                fs_type: "xfs".into(),
                device: (8, 17)
            }
        );
        let on = mount_of(Path::new("/mnt/data disk/x/y"), &m).unwrap();
        assert_eq!(on.point, "/mnt/data disk");
        assert_eq!(mount_of(Path::new("/var/lib"), &m).unwrap().point, "/");
    }

    #[test]
    fn diskstats_sectors_become_kilobytes_and_queue_is_the_weighted_time() {
        let d = parse_disks(DISKS);
        let (dev, sda) = &d[0];
        assert_eq!(*dev, (8, 1));
        assert_eq!(
            (sda.reads, sda.writes, sda.read_kb, sda.write_kb),
            (100, 200, 1000, 2000)
        );
        assert_eq!(
            (sda.read_ms, sda.write_ms, sda.io_ms, sda.queue),
            (30, 60, 90, 120)
        );
    }

    #[test]
    fn a_real_directory_reports_a_capacity_that_adds_up() {
        let dir = std::env::temp_dir();
        let r = read(&[dir.clone(), dir]);
        assert_eq!(r.volumes.len(), 1, "one volume per distinct mount");
        let v = &r.volumes[0];
        assert!(v.total > 0 && v.free <= v.total && v.available <= v.free);
        let mut out = Vec::new();
        write(&mut out, &r, 7).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(json["total"]["total_in_bytes"], v.total);
        assert_eq!(json["data"][0]["path"], v.path.as_str());
        assert!(json["io_stats"]["total"]["operations"].is_u64());
    }
}
