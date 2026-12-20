//! A shard's published commit: its term, and where each segment file is.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/store/CommitManifest.java`
//! (`fromStream`). The manifest is the value of the shard's commit register,
//! JSON with these fields, any order:
//!
//! - `term` (required): the publishing writer's term;
//! - `writer`: its node id, or null;
//! - `files` (required): file name to [`FileLocation`] text;
//! - `lengths`: file name to length, for whichever files are known;
//! - `wal_ordinal`, `stage_seq`: how far into the write log the commit
//!   reaches, and its place among staged commits; negative when absent;
//! - `digest`: the pruning digest ([`PruningDigest`]);
//! - `docs`: the commit's live document count (ADR 0111), absent from a
//!   Java writer's;
//! - `holders`: the holders its copy gate confirmed, at most
//!   [`MAX_HOLDERS`] (ADR 0907), absent from a Java writer's;
//! - anything else is skipped, as the Java skips it.
//!
//! Differences from the Java, each stricter: a file named twice in `files` or
//! `lengths` is refused (the Java keeps the last), a recorded length that
//! disagrees with the location's range is refused (the Java prefers the
//! recorded one), and more than [`MAX_FILES`] files is refused.

use std::borrow::Cow;

use crate::error::{FormatError, corrupt, len64};
use crate::field_bounds::FieldBounds;
use crate::json::{Reader, Token};
use crate::json_write::{push_string, push_u64};
use crate::location::FileLocation;
pub use crate::manifest_holders::{MAX_HOLDERS, with_holders};
use crate::pruning_digest::PruningDigest;

const WHAT: &str = "commit manifest";

/// The most files one manifest may name. A Lucene commit holds about a dozen
/// files a segment, and a shard keeps tens of segments.
pub const MAX_FILES: usize = 16_384;

/// One file to record in a manifest being written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry<'a> {
    /// The Lucene file name.
    pub name: &'a str,
    /// Its location as recorded: [`FileLocation::encode`]'s text.
    pub location: String,
    /// Its length.
    pub length: u64,
}

/// A commit manifest as `CommitManifest.toBytes` writes it: `term`,
/// `writer` when there is one, `files`, `lengths`, then `wal_ordinal` and
/// `stage_seq` when not negative. Files are written by name, so the same
/// commit is the same bytes (the Java's order is a salted map's). No
/// pruning digest is written: a manifest without one is valid
/// ([`encode_with_digest`] writes one).
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a name that is empty or given twice, a
/// location no reader follows, a length the location's range disagrees with
/// or a term past `i64`; [`FormatError::TooLarge`] past [`MAX_FILES`].
pub fn encode(
    term: u64,
    writer: Option<&str>,
    files: &[ManifestEntry<'_>],
    wal_ordinal: i64,
    stage_sequence: i64,
) -> Result<Vec<u8>, FormatError> {
    encode_with_digest(term, writer, files, wal_ordinal, stage_sequence, None)
}

/// [`encode`], with the commit's pruning digest after `lengths` and before
/// `wal_ordinal`, where the Java writes it; none, or an empty one, is not
/// written.
///
/// # Errors
///
/// As [`encode`].
pub fn encode_with_digest(
    term: u64,
    writer: Option<&str>,
    files: &[ManifestEntry<'_>],
    wal_ordinal: i64,
    stage_sequence: i64,
    digest: Option<&PruningDigest>,
) -> Result<Vec<u8>, FormatError> {
    encode_with_docs(
        term,
        writer,
        files,
        wal_ordinal,
        stage_sequence,
        digest,
        None,
    )
}

/// [`encode_with_digest`], with the commit's live document count as `docs`
/// after the digest and before `wal_ordinal`; none is not written (ADR 0111).
///
/// # Errors
///
/// As [`encode`].
pub fn encode_with_docs(
    term: u64,
    writer: Option<&str>,
    files: &[ManifestEntry<'_>],
    wal_ordinal: i64,
    stage_sequence: i64,
    digest: Option<&PruningDigest>,
    docs: Option<u64>,
) -> Result<Vec<u8>, FormatError> {
    if files.len() > MAX_FILES {
        return Err(FormatError::TooLarge {
            what: WHAT,
            limit: len64(MAX_FILES),
            actual: len64(files.len()),
        });
    }
    if i64::try_from(term).is_err() {
        return Err(corrupt(WHAT, "the term is past a signed 64-bit integer"));
    }
    // ALLOC: one reference a file, at most MAX_FILES, sorted by name.
    let mut sorted: Vec<&ManifestEntry<'_>> = files.iter().collect();
    sorted.sort_unstable_by(|a, b| a.name.cmp(b.name));
    for pair in sorted.windows(2) {
        if matches!(pair, [a, b] if a.name == b.name) {
            return Err(corrupt(WHAT, "a file is named twice"));
        }
    }
    for entry in &sorted {
        if entry.name.is_empty() {
            return Err(corrupt(WHAT, "a file has no name"));
        }
        let location = FileLocation::parse(&entry.location)?;
        if location
            .range()
            .is_some_and(|(_, length)| length != entry.length)
        {
            return Err(corrupt(
                WHAT,
                "a length disagrees with its location's range",
            ));
        }
    }
    // ALLOC: the manifest, about a hundred bytes a file, once a publish.
    let mut out: Vec<u8> = Vec::with_capacity(files.len().saturating_mul(96).saturating_add(64));
    out.extend_from_slice(b"{\"term\":");
    push_u64(&mut out, term);
    if let Some(writer) = writer {
        out.extend_from_slice(b",\"writer\":");
        push_string(&mut out, writer);
    }
    out.extend_from_slice(b",\"files\":{");
    for (i, entry) in sorted.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        push_string(&mut out, entry.name);
        out.push(b':');
        push_string(&mut out, &entry.location);
    }
    out.push(b'}');
    if !sorted.is_empty() {
        out.extend_from_slice(b",\"lengths\":{");
        for (i, entry) in sorted.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            push_string(&mut out, entry.name);
            out.push(b':');
            push_u64(&mut out, entry.length);
        }
        out.push(b'}');
    }
    if let Some(digest) = digest.filter(|d| !d.has_no_fields()) {
        out.extend_from_slice(b",\"digest\":");
        digest.write_json(&mut out);
    }
    if let Some(bounds) = digest.map(PruningDigest::bounds).filter(|b| !b.is_empty()) {
        out.extend_from_slice(b",\"field_bounds\":");
        bounds.write_json(&mut out);
    }
    if let Some(docs) = docs {
        out.extend_from_slice(b",\"docs\":");
        push_u64(&mut out, docs);
    }
    for (name, value) in [("wal_ordinal", wal_ordinal), ("stage_seq", stage_sequence)] {
        if let Ok(value) = u64::try_from(value) {
            out.extend_from_slice(b",\"");
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b"\":");
            push_u64(&mut out, value);
        }
    }
    out.push(b'}');
    Ok(out)
}

/// One file a manifest names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile<'a> {
    /// The Lucene file name.
    pub name: Cow<'a, str>,
    /// Where its bytes are, as recorded.
    pub location: FileLocation<'a>,
    /// Its length: the recorded one, else the location's range length.
    pub length: Option<u64>,
}

/// A parsed commit manifest, borrowing from the register's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitManifest<'a> {
    /// The publishing writer's term.
    pub term: u64,
    /// The publishing node, when recorded.
    pub writer: Option<Cow<'a, str>>,
    /// The highest write-log ordinal of `term` the commit holds, or negative.
    pub wal_ordinal: i64,
    /// The commit's place among those its writer staged, or negative.
    pub stage_sequence: i64,
    /// The pruning digest, when the manifest carries one.
    pub digest: Option<PruningDigest>,
    /// The live documents of the commit, or negative when the manifest does
    /// not say (a Java writer's): unknown, never zero.
    pub docs: i64,
    /// The holders the commit's copy gate confirmed, at most
    /// [`MAX_HOLDERS`]; empty when the manifest names none.
    pub holders: Vec<Cow<'a, str>>,
    files: Vec<ManifestFile<'a>>,
}

impl<'a> CommitManifest<'a> {
    /// Parses a manifest from the register's value (after the generation).
    ///
    /// # Errors
    ///
    /// [`FormatError::Corrupt`] for malformed JSON, a missing `term` or
    /// `files`, a bad location or length, or a file named twice;
    /// [`FormatError::TooLarge`] past [`MAX_FILES`].
    pub fn parse(value: &'a [u8]) -> Result<Self, FormatError> {
        let mut json = Reader::new(value, WHAT);
        json.start_object("expected an object")?;
        let mut term: Option<i64> = None;
        let mut writer = None;
        let mut wal_ordinal = -1i64;
        let mut stage_sequence = -1i64;
        let mut digest = None;
        let mut docs = -1i64;
        // ALLOC: none until a manifest names holders, at most MAX_HOLDERS.
        let mut holders = Vec::new();
        let mut saw_files = false;
        // ALLOC: one entry a file, at most MAX_FILES (checked before each push).
        let mut files: Vec<ManifestFile<'a>> = Vec::new();
        // ALLOC: one entry a recorded length, at most MAX_FILES (checked before each push).
        let mut lengths: Vec<(Cow<'a, str>, u64)> = Vec::new();
        while let Some(field) = json.next_field()? {
            if !matches!(
                field.as_ref(),
                "files"
                    | "lengths"
                    | "digest"
                    | "field_bounds"
                    | "docs"
                    | "term"
                    | "wal_ordinal"
                    | "stage_seq"
                    | "writer"
                    | "holders"
            ) {
                json.skip_value()?;
                continue;
            }
            if field == "digest" {
                if !json.next_is_object() {
                    return Err(json.error("digest must be an object"));
                }
                let numeric = PruningDigest::read(&mut json)?;
                digest = Some(
                    numeric.with_bounds(
                        digest
                            .map(|d: PruningDigest| d.bounds().clone())
                            .unwrap_or_default(),
                    ),
                );
                continue;
            }
            if field == "field_bounds" {
                if !json.next_is_object() {
                    return Err(json.error("field_bounds must be an object"));
                }
                let bounds = FieldBounds::read(&mut json)?;
                digest = Some(digest.unwrap_or_default().with_bounds(bounds));
                continue;
            }
            if field == "holders" {
                holders = crate::manifest_holders::read_holders(&mut json)?;
                continue;
            }
            let token = json.expect_token()?;
            match field.as_ref() {
                "files" => {
                    expect_object(&json, &token, "files must be an object")?;
                    saw_files = true;
                    read_files(&mut json, &mut files)?;
                }
                "lengths" => {
                    expect_object(&json, &token, "lengths must be an object")?;
                    read_lengths(&mut json, &mut lengths)?;
                }
                "docs" => match token {
                    Token::Int(number) if number >= 0 => docs = number,
                    _ => return Err(json.error("docs must be a non-negative integer")),
                },
                "term" | "wal_ordinal" | "stage_seq" => {
                    let Token::Int(number) = token else {
                        return Err(json.error("term, wal_ordinal and stage_seq must be integers"));
                    };
                    match field.as_ref() {
                        "term" => term = Some(number),
                        "wal_ordinal" => wal_ordinal = number,
                        _ => stage_sequence = number,
                    }
                }
                "writer" if token == Token::Null => writer = None,
                _ => {
                    let Token::Str(name) = token else {
                        return Err(json.error("writer must be a string"));
                    };
                    writer = Some(name);
                }
            }
        }
        json.finish()?;
        let term = match term {
            Some(t) if t >= 0 && saw_files => u64::try_from(t).unwrap_or_default(),
            _ => return Err(corrupt(WHAT, "missing term or files")),
        };
        files.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        refuse_duplicates(
            files
                .windows(2)
                .any(|w| matches!(w, [a, b] if a.name == b.name)),
        )?;
        lengths.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        refuse_duplicates(
            lengths
                .windows(2)
                .any(|w| matches!(w, [a, b] if a.0 == b.0)),
        )?;
        for (name, length) in lengths {
            // A length for a file `files` does not name is kept by the Java and never read.
            let found = files.binary_search_by(|f| f.name.as_ref().cmp(name.as_ref()));
            let Some(file) = found.ok().and_then(|at| files.get_mut(at)) else {
                continue;
            };
            if file.length.is_some_and(|ranged| ranged != length) {
                return Err(corrupt(
                    WHAT,
                    "a recorded length disagrees with the file's range",
                ));
            }
            file.length = Some(length);
        }
        Ok(Self {
            term,
            writer,
            wal_ordinal,
            stage_sequence,
            digest,
            docs,
            holders,
            files,
        })
    }

    /// Every file, in name order.
    pub fn files(&self) -> &[ManifestFile<'a>] {
        &self.files
    }

    /// One file, if the manifest names it.
    pub fn file(&self, name: &str) -> Option<&ManifestFile<'a>> {
        self.files
            .binary_search_by(|f| f.name.as_ref().cmp(name))
            .ok()
            .and_then(|at| self.files.get(at))
    }
}

fn refuse_duplicates(found: bool) -> Result<(), FormatError> {
    if found {
        Err(corrupt(WHAT, "a file is named twice"))
    } else {
        Ok(())
    }
}

fn expect_object(
    json: &Reader<'_>,
    token: &Token<'_>,
    reason: &'static str,
) -> Result<(), FormatError> {
    if *token == Token::StartObject {
        Ok(())
    } else {
        Err(json.error(reason))
    }
}

fn check_count(count: usize) -> Result<(), FormatError> {
    if count >= MAX_FILES {
        return Err(FormatError::TooLarge {
            what: WHAT,
            limit: len64(MAX_FILES),
            actual: len64(count.saturating_add(1)),
        });
    }
    Ok(())
}

fn read_files<'a>(
    json: &mut Reader<'a>,
    files: &mut Vec<ManifestFile<'a>>,
) -> Result<(), FormatError> {
    loop {
        let Some(name) = json.next_field()? else {
            return Ok(());
        };
        let Token::Str(Cow::Borrowed(recorded)) = json.expect_token()? else {
            // An escaped location would need an owned copy for the location to
            // borrow from; the shell never writes one, since locations are ASCII.
            return Err(json.error("expected a file location"));
        };
        let location = FileLocation::parse(recorded)?;
        check_count(files.len())?;
        files.push(ManifestFile {
            name,
            length: location.range().map(|(_, length)| length),
            location,
        });
    }
}

fn read_lengths<'a>(
    json: &mut Reader<'a>,
    lengths: &mut Vec<(Cow<'a, str>, u64)>,
) -> Result<(), FormatError> {
    loop {
        let Some(name) = json.next_field()? else {
            return Ok(());
        };
        let Token::Int(length) = json.expect_token()? else {
            return Err(json.error("expected a file length"));
        };
        let length = u64::try_from(length).map_err(|_| json.error("negative file length"))?;
        check_count(lengths.len())?;
        lengths.push((name, length));
    }
}
