//! A cat table drawn as text for a person at a terminal, or as JSON for a
//! caller that asked for a structured format, whole or as one page of a
//! `_list` walk.

use std::cmp::Ordering;

use oss_doc::mapping::json::write_str;

/// The words of the refusal when `h` selects columns.
const COLUMNS: &str = "'h' selects columns, which this implementation does not support; it answers \
     with a fixed column set, and returning that while accepting 'h' would hand back a table that \
     is not the one asked for";

/// The words of the refusal when `s` sorts.
const SORT: &str =
    "'s' sorts, which this implementation does not support; rows come back in a fixed order";

/// Why a request's `h` or `s` cannot be answered; nothing when it can.
#[must_use]
pub fn unsupported(columns: Option<&str>, sort: Option<&str>) -> Option<&'static str> {
    if columns.is_some() {
        Some(COLUMNS)
    } else if sort.is_some() {
        Some(SORT)
    } else {
        None
    }
}

/// Where a page of a `_list` walk ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page<'a> {
    /// The array's key in a structured answer.
    pub entity: &'a str,
    /// Where the next page starts; nothing on the last page.
    pub next_token: Option<&'a str>,
}

/// A table's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// Whether the body is JSON, else plain text.
    pub structured: bool,
    /// The body.
    pub body: String,
}

/// The cell of a value a row has none of: drawn blank in text and as JSON `null`, as
/// `RestTable` draws a null (a NUL cannot be any name or value a row holds).
pub const NULL: &str = "\0";

/// A table of `N` columns.
#[derive(Clone, Debug)]
pub struct Table<const N: usize> {
    headers: [&'static str; N],
    /// Other names a column answers to: (alias, header).
    aliases: &'static [(&'static str, &'static str)],
    rows: Vec<[String; N]>,
    /// The columns drawn, each with the name it is headed by; the default
    /// columns under their own names when nothing was selected.
    shown: Option<Vec<(usize, &'static str)>>,
    /// The columns drawn when `h` selects none; every column when empty.
    defaults: &'static [&'static str],
}

impl<const N: usize> Table<N> {
    /// An empty table with these columns.
    #[must_use]
    pub fn new(headers: [&'static str; N]) -> Self {
        Self {
            headers,
            aliases: &[],
            // ALLOC: empty until rows are added.
            rows: Vec::new(),
            shown: None,
            defaults: &[],
        }
    }

    /// The table drawing only `defaults` unless `h` selects others: a
    /// column that costs a read to fill is drawn only when asked for.
    #[must_use]
    pub fn with_defaults(mut self, defaults: &'static [&'static str]) -> Self {
        self.defaults = defaults;
        self
    }

    /// Whether column `header` is drawn.
    #[must_use]
    pub fn draws(&self, header: &str) -> bool {
        self.columns()
            .iter()
            .any(|(i, _)| self.headers.get(*i).is_some_and(|h| *h == header))
    }

    /// Sets column `header` of each row to what `cell` makes of the row,
    /// `null` when it makes nothing.
    pub fn fill(&mut self, header: &str, mut cell: impl FnMut(&[String; N]) -> Option<String>) {
        let Some(i) = self.headers.iter().position(|h| *h == header) else {
            return;
        };
        for row in &mut self.rows {
            // ALLOC: one cell a row, replacing the one there.
            let value = cell(row).unwrap_or_else(|| NULL.to_owned());
            if let Some(slot) = row.get_mut(i) {
                *slot = value;
            }
        }
    }

    /// The table with these other names for its columns, as (alias, header).
    #[must_use]
    pub fn with_aliases(mut self, aliases: &'static [(&'static str, &'static str)]) -> Self {
        self.aliases = aliases;
        self
    }

    /// The column `name` names, by its header or an alias.
    fn column(&self, name: &str) -> Option<(usize, &'static str)> {
        if let Some(i) = self.headers.iter().position(|h| *h == name) {
            return self.headers.get(i).map(|h| (i, *h));
        }
        self.aliases
            .iter()
            .filter(|(a, _)| *a == name)
            .find_map(|(alias, header)| {
                let i = self.headers.iter().position(|h| h == header)?;
                Some((i, *alias))
            })
    }

    /// Selects and orders what is drawn, as `RestTable` does: `columns` (the
    /// `h` parameter) names columns by header, alias or `*` glob, in the
    /// order given, each once, dropping a name no column has; `sort` (the
    /// `s` parameter) orders the rows by columns named or aliased, each
    /// `:asc` (the default) or `:desc`, numbers as numbers and `null` first,
    /// rows that tie keeping their order.
    ///
    /// # Errors
    ///
    /// The words of the refusal of a sort key no column has.
    pub fn shape(&mut self, columns: Option<&str>, sort: Option<&str>) -> Result<(), String> {
        if let Some(sort) = sort {
            // ALLOC: one key a sort column, bounded by the parameter.
            let mut keys = Vec::new();
            for key in sort.split(',').map(str::trim).filter(|k| !k.is_empty()) {
                let (name, desc) = match key.strip_suffix(":desc") {
                    Some(name) => (name, true),
                    None => (key.strip_suffix(":asc").unwrap_or(key), false),
                };
                let Some((i, _)) = self.column(name) else {
                    // ALLOC: error path; one message.
                    return Err(format!("Unable to sort by unknown sort key `{name}`"));
                };
                keys.push((i, desc));
            }
            self.rows.sort_by(|a, b| {
                keys.iter()
                    .map(|&(i, desc)| {
                        let o = compare(&a[i], &b[i]);
                        if desc { o.reverse() } else { o }
                    })
                    .find(|o| o.is_ne())
                    .unwrap_or(Ordering::Equal)
            });
        }
        if let Some(columns) = columns {
            // ALLOC: one entry a column, at most N.
            let mut shown: Vec<(usize, &'static str)> = Vec::new();
            let mut add = |c: (usize, &'static str)| {
                if !shown.iter().any(|s| s.1 == c.1) {
                    shown.push(c);
                }
            };
            for name in columns.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                if name.contains('*') {
                    for (i, header) in self.headers.iter().enumerate() {
                        let aliased = self
                            .aliases
                            .iter()
                            .any(|(a, h)| h == header && glob(name, a));
                        if glob(name, header) || aliased {
                            add((i, header));
                        }
                    }
                } else if let Some(c) = self.column(name) {
                    add(c);
                }
            }
            self.shown = Some(shown);
        }
        Ok(())
    }

    /// The columns drawn, with the names they are headed by.
    fn columns(&self) -> Vec<(usize, &'static str)> {
        match &self.shown {
            Some(shown) => shown.clone(),
            // ALLOC: one entry a column, N.
            None => self
                .headers
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, h)| self.defaults.is_empty() || self.defaults.contains(h))
                // ALLOC: one entry a column, at most N.
                .collect(),
        }
    }

    /// Adds a row.
    pub fn row(&mut self, cells: [String; N]) {
        // ALLOC: one row, bounded by the rows the caller read.
        self.rows.push(cells);
    }

    /// Adds a row in which a missing cell is null: blank in text, `null` in JSON.
    pub fn row_opt(&mut self, cells: [Option<String>; N]) {
        // ALLOC: one null cell for each missing cell.
        self.row(cells.map(|c| c.unwrap_or_else(|| NULL.to_owned())));
    }

    /// The table in the format asked for (`text` or none is text, anything
    /// else is structured), with the header row when `verbose`.
    #[must_use]
    pub fn answer(&self, format: Option<&str>, verbose: bool, page: Option<Page<'_>>) -> Answer {
        match format {
            None | Some("text") => Answer {
                structured: false,
                body: self.text(verbose, page),
            },
            Some(_) => Answer {
                structured: true,
                body: self.json(page),
            },
        }
    }

    /// The table as aligned text: each cell but a row's last is padded to
    /// its column's widest plus one space; the header row only when
    /// `verbose`; a page ends with its `next_token` line.
    #[must_use]
    pub fn text(&self, verbose: bool, page: Option<Page<'_>>) -> String {
        let columns = self.columns();
        // ALLOC: one width a column drawn, at most N.
        let mut widths = vec![0usize; columns.len()];
        if verbose {
            for (w, (_, h)) in widths.iter_mut().zip(&columns) {
                *w = width(h);
            }
        }
        for row in &self.rows {
            for (w, (i, _)) in widths.iter_mut().zip(&columns) {
                *w = (*w).max(width(blank(&row[*i])));
            }
        }
        // ALLOC: one string, bounded by the rows the caller read.
        let mut out = String::new();
        if verbose {
            // ALLOC: one name a column drawn, at most N.
            let names: Vec<&str> = columns.iter().map(|(_, h)| *h).collect();
            line(&mut out, &names, &widths);
        }
        for row in &self.rows {
            // ALLOC: one reference a column drawn, at most N.
            let cells: Vec<&str> = columns.iter().map(|(i, _)| blank(&row[*i])).collect();
            line(&mut out, &cells, &widths);
        }
        if let Some(page) = page {
            out.push_str("next_token ");
            out.push_str(page.next_token.unwrap_or("null"));
            out.push('\n');
        }
        out
    }

    /// The table as JSON: an array of objects whose fields are all strings,
    /// or for a page an object holding `next_token` and that array.
    #[must_use]
    pub fn json(&self, page: Option<Page<'_>>) -> String {
        // ALLOC: one string, bounded by the rows the caller read.
        let mut out = String::new();
        if let Some(page) = page {
            out.push_str("{\"next_token\":");
            match page.next_token {
                Some(token) => write_str(&mut out, token),
                None => out.push_str("null"),
            }
            out.push(',');
            write_str(&mut out, page.entity);
            out.push(':');
        }
        let columns = self.columns();
        out.push('[');
        for (n, row) in self.rows.iter().enumerate() {
            if n > 0 {
                out.push(',');
            }
            out.push('{');
            for (n, (i, header)) in columns.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                write_str(&mut out, header);
                out.push(':');
                match row[*i].as_str() {
                    NULL => out.push_str("null"),
                    cell => write_str(&mut out, cell),
                }
            }
            out.push('}');
        }
        out.push(']');
        if page.is_some() {
            out.push('}');
        }
        out
    }
}

/// What text draws for a cell: nothing for a null.
fn blank(cell: &str) -> &str {
    if cell == NULL { "" } else { cell }
}

/// How two cells sort: `null` first, numbers as numbers, else as text.
fn compare(a: &str, b: &str) -> Ordering {
    match (a, b) {
        (NULL, NULL) => Ordering::Equal,
        (NULL, _) => Ordering::Less,
        (_, NULL) => Ordering::Greater,
        _ => match (a.parse::<f64>(), b.parse::<f64>()) {
            (Ok(x), Ok(y)) => x.total_cmp(&y),
            _ => a.cmp(b),
        },
    }
}

/// Whether `name` matches `glob`, `*` matching any run, as `Regex.simpleMatch`.
fn glob(glob: &str, name: &str) -> bool {
    // Iterative two-pointer match over bytes (`*` is ASCII, so a literal
    // byte run matches exactly what a character run would): at most
    // pattern x name steps, no recursion.
    let (pattern, text) = (glob.as_bytes(), name.as_bytes());
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p = p.saturating_add(1);
            }
            Some(c) if text.get(t) == Some(c) => {
                p = p.saturating_add(1);
                t = t.saturating_add(1);
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp.saturating_add(1);
                    t = st.saturating_add(1);
                    star = Some((sp, t));
                }
                None => return false,
            },
        }
    }
    pattern
        .get(p..)
        .unwrap_or_default()
        .iter()
        .all(|&c| c == b'*')
}

/// A cell's width in UTF-16 units, as Java's `String.length` counts it.
fn width(cell: &str) -> usize {
    cell.encode_utf16().count()
}

fn line<S: AsRef<str>>(out: &mut String, cells: &[S], widths: &[usize]) {
    let last = cells.len().saturating_sub(1);
    for (i, (cell, w)) in cells.iter().zip(widths).enumerate() {
        let cell = cell.as_ref();
        out.push_str(cell);
        if i < last {
            for _ in 0..w.saturating_sub(width(cell)).saturating_add(1) {
                out.push(' ');
            }
        }
    }
    out.push('\n');
}
