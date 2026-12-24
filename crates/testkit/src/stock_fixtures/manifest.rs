//! `manifest.tsv`: a header row naming the columns, then one row per frame.

use std::io;
use std::str::FromStr;

const COLUMNS: [&str; 12] = [
    "seq",
    "conn",
    "to_node",
    "direction",
    "kind",
    "action",
    "request_id",
    "version",
    "status",
    "compressed",
    "bytes",
    "file",
];

/// Which way a frame went on its connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// From the node that opened the connection to the node it reached.
    Out,
    /// Back from the node that was reached.
    In,
}

/// What a frame is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A request; its action is in its variable header.
    Request,
    /// A response; its action is its request's.
    Response,
    /// A response carrying an exception.
    Error,
}

/// One saved frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Its place in the recording, from 1.
    pub seq: u64,
    /// The connection it travelled on, numbered by the recorder.
    pub conn: u64,
    /// The node the connection was opened to.
    pub to_node: u32,
    /// Which way it went.
    pub direction: Direction,
    /// Request, response or error.
    pub kind: Kind,
    /// The action: a request's own, a response's request's.
    pub action: String,
    /// The request id in its fixed header.
    pub request_id: i64,
    /// The version in its fixed header, unmasked (`3100099` for 3.10.0).
    pub version: u32,
    /// The status byte in its fixed header.
    pub status: u8,
    /// Whether the status says the message is compressed.
    pub compressed: bool,
    /// The whole frame's length.
    pub bytes: usize,
    /// Its file, relative to the recording's directory.
    pub file: String,
}

fn bad(line: usize, why: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("manifest.tsv line {line}: {why}"),
    )
}

fn num<T: FromStr>(line: usize, column: &str, value: &str) -> io::Result<T> {
    value
        .parse()
        .map_err(|_| bad(line, format_args!("{column} is not a number: {value:?}")))
}

pub(super) fn parse(text: &str) -> io::Result<Vec<Entry>> {
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split('\t').collect();
    if header != COLUMNS {
        return Err(bad(
            1,
            format_args!("the header is not {}", COLUMNS.join(" ")),
        ));
    }
    lines
        .enumerate()
        .filter(|(_, row)| !row.is_empty())
        .map(|(i, row)| row_entry(i.saturating_add(2), row))
        .collect()
}

fn row_entry(line: usize, row: &str) -> io::Result<Entry> {
    let cells: Vec<&str> = row.split('\t').collect();
    let [
        seq,
        conn,
        to_node,
        direction,
        kind,
        action,
        request_id,
        version,
        status,
        compressed,
        bytes,
        file,
    ] = cells[..]
    else {
        return Err(bad(
            line,
            format_args!("{} columns, not {}", cells.len(), COLUMNS.len()),
        ));
    };
    let direction = match direction {
        "out" => Direction::Out,
        "in" => Direction::In,
        other => return Err(bad(line, format_args!("direction {other:?}"))),
    };
    let kind = match kind {
        "request" => Kind::Request,
        "response" => Kind::Response,
        "error" => Kind::Error,
        other => return Err(bad(line, format_args!("kind {other:?}"))),
    };
    let compressed = match compressed {
        "0" => false,
        "1" => true,
        other => return Err(bad(line, format_args!("compressed {other:?}"))),
    };
    let inside = !file.is_empty()
        && !file.contains('\\')
        && std::path::Path::new(file)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !inside {
        return Err(bad(
            line,
            format_args!("file {file:?} is not inside the recording"),
        ));
    }
    Ok(Entry {
        seq: num(line, "seq", seq)?,
        conn: num(line, "conn", conn)?,
        to_node: num(line, "to_node", to_node)?,
        direction,
        kind,
        action: action.to_owned(),
        request_id: num(line, "request_id", request_id)?,
        version: num(line, "version", version)?,
        status: num(line, "status", status)?,
        compressed,
        bytes: num(line, "bytes", bytes)?,
        file: file.to_owned(),
    })
}
