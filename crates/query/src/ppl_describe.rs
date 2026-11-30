//! The PPL `describe <index>` command: the index's columns with their PPL type names.

use std::collections::BTreeMap;

use crate::meta::{DESCRIBE, column_row, schema};
use crate::result::{Out, jdbc};
use crate::{Error, Limits, Mapping};

/// The index a statement `describe <name>` asks about, or `None` for any other statement
/// (a pattern or a list of names is left to the pipeline parser, which refuses it).
#[must_use]
pub fn ppl_describe_target(src: &str, limits: &Limits) -> Option<String> {
    if src.len() > limits.max_statement_bytes {
        return None;
    }
    let mut words = src.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("describe") {
        return None;
    }
    let name = words.next()?;
    let plain = !name.contains(['*', ',', '|', '\'', '"', '`', '%']);
    (plain && words.next().is_none()).then(|| name.to_owned())
}

/// The PPL name of a mapping type, or a refusal for a type this port has not recorded.
fn ppl_type(es: &str) -> Result<&'static str, Error> {
    Ok(match es {
        "long" => "bigint",
        "integer" => "int",
        "short" => "smallint",
        "byte" => "tinyint",
        "float" | "half_float" => "float",
        "double" | "scaled_float" => "double",
        "keyword" | "text" | "match_only_text" => "string",
        "date" | "date_nanos" => "timestamp",
        "boolean" => "boolean",
        "ip" => "ip",
        "object" => "struct",
        "nested" => "array",
        _ => return Err(Error::unsupported("describe of a field of this type")),
    })
}

/// The names under `prefix` in the plugin's order: the top level in hash order, an object's
/// fields in name order straight after the object (the recorded index has one object of two
/// fields, so a longer one is asserted by name order, not recorded).
fn ordered(all: &BTreeMap<String, String>, prefix: &str, out: &mut Vec<String>) {
    let level: Vec<String> = all
        .keys()
        .filter(|k| {
            k.strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty() && !rest.contains('.'))
        })
        .cloned()
        .collect();
    let level = if prefix.is_empty() {
        crate::hashorder::iteration_order(level)
    } else {
        level
    };
    for name in level {
        out.push(name.clone());
        ordered(all, &format!("{name}."), out);
    }
}

/// The JDBC answer of `describe <table>`, at most `limit` rows.
///
/// # Errors
///
/// A field whose type has no recorded PPL name, or a result past the writer's bound.
pub fn ppl_describe(
    cluster: &str,
    table: &str,
    mapping: &Mapping,
    limit: usize,
) -> Result<String, Error> {
    let all = mapping.all_columns();
    let mut names = Vec::new();
    ordered(&all, "", &mut names);
    let mut rows = Vec::new();
    for (at, name) in names.iter().enumerate().take(limit) {
        let ty = ppl_type(all.get(name).map_or("", String::as_str))?;
        let ordinal = i64::try_from(at).unwrap_or(i64::MAX);
        rows.push(column_row(cluster, table, name, ty, ordinal));
    }
    let cols: Vec<(&str, &str)> = DESCRIBE
        .iter()
        .map(|(n, t)| {
            let t = match *t {
                "keyword" => "string",
                "integer" => "int",
                "short" => "smallint",
                other => other,
            };
            (*n, t)
        })
        .collect();
    let mut out = Out::new(usize::MAX);
    jdbc(&mut out, schema(&cols), &rows, true)?;
    Ok(out.finish())
}
