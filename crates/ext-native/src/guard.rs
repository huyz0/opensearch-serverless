//! The crash-loop guard ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md),
//! section 6): a marker file names each native plugin that has been called
//! since start, and a clean shutdown removes it. A start that finds a marker
//! knows the plugin was active when the process last died; two such starts
//! in a row for the same plugin and policy entry refuse it until the entry
//! changes. The files are node-local and advisory: losing them is safe, and
//! no store request is made.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::trust::hash_hex;

/// Unclean exits in a row, with the plugin active, that refuse it.
pub const STRIKES: u32 = 2;

/// The most bytes a guard file is read up to: a hash, a space and a count.
const MAX_FILE: usize = 128;

/// The marker and strike files of the plugins in one directory.
#[derive(Clone, Debug)]
pub struct CrashGuard {
    dir: PathBuf,
}

impl CrashGuard {
    /// A guard keeping its files in `dir`, created on the first write.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory the files are kept in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, id: &str, ext: &str) -> PathBuf {
        // The id is hashed so any id is a safe file name.
        let name = hash_hex(id.as_bytes());
        self.dir.join(format!("{}.{ext}", &name[..32])) // ALLOC: start-time, one path.
    }

    /// Judges plugin `id` under policy entry `entry` (a hash of it) at start,
    /// and clears the marker the last run left. Answers whether it may load:
    /// false once it was active at [`STRIKES`] unclean exits in a row under
    /// this entry. A clean start in between, or a changed entry, clears the
    /// count; a refused plugin stays refused while the entry is the same.
    pub fn admit(&self, id: &str, entry: &str) -> bool {
        let marker = self.file(id, "active");
        let strikes_file = self.file(id, "strikes");
        let active = read_small(&marker);
        let recorded = read_small(&strikes_file).and_then(|t| {
            let (hash, n) = t.split_once(' ')?;
            Some((hash.to_owned(), n.trim().parse::<u32>().ok()?))
        });
        let before = match recorded {
            Some((hash, n)) if hash == entry => n,
            _ => 0,
        };
        let strikes = match active.as_deref() {
            Some(hash) if hash == entry => before.saturating_add(1),
            Some(_) => 0,
            None if before >= STRIKES => before,
            None => 0,
        };
        let _ = fs::remove_file(&marker);
        if strikes == 0 {
            let _ = fs::remove_file(&strikes_file);
        } else {
            write_small(&self.dir, &strikes_file, &format!("{entry} {strikes}")); // ALLOC: start-time, one line.
        }
        strikes < STRIKES
    }

    /// Records that plugin `id` under `entry` is active: called before its
    /// first call, so an unclean exit from then on counts against it.
    pub fn mark(&self, id: &str, entry: &str) {
        write_small(&self.dir, &self.file(id, "active"), entry);
    }

    /// Runs `load` (the library's constructors and its init) with plugin
    /// `id` marked active, so a crash inside it counts as a strike as a crash
    /// in a call does; the marker is removed when `load` returns, and the
    /// first call marks it again.
    pub fn while_loading<R>(&self, id: &str, entry: &str, load: impl FnOnce() -> R) -> R {
        self.mark(id, entry);
        let loaded = load();
        let _ = fs::remove_file(self.file(id, "active"));
        loaded
    }

    /// Removes every marker at a clean shutdown; answers how many it removed.
    /// The strike files stay, so a refused plugin stays refused.
    pub fn release(&self) -> usize {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        entries
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "active"))
            .filter(|e| fs::remove_file(e.path()).is_ok())
            .count()
    }
}

/// The text of a guard file, or none when it is absent, unreadable, too long
/// or not UTF-8: each reads as no record, which is the safe side.
fn read_small(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut buf = [0u8; MAX_FILE + 1];
    let mut len = 0;
    loop {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len = len.saturating_add(n),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
        if len > MAX_FILE {
            return None;
        }
    }
    std::str::from_utf8(&buf[..len]).ok().map(str::to_owned) // ALLOC: start-time, at most MAX_FILE bytes.
}

/// Writes a guard file whole (a temporary name, then a rename), creating the
/// directory; a failure is ignored, as the guard is advisory.
fn write_small(dir: &Path, path: &Path, text: &str) {
    use std::os::unix::fs::DirBuilderExt;
    // Private, as the library copies beside it are: the guard directory may
    // sit in the plugin directory, which a load refuses when open to others.
    if let Err(e) = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return;
    }
    let tmp = path.with_extension("tmp");
    let written = fs::File::create(&tmp).and_then(|mut f| f.write_all(text.as_bytes()));
    if written.is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}
