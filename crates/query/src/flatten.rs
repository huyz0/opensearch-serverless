//! The PPL `flatten` command: the leaves of an object lifted into columns of their own.

use crate::Error;
use crate::ast::{Item, Select};
use crate::mapping::Mapping;

/// The leaves directly under the object `object`, as `(path, name)` in name order, named by
/// `given` when it is not empty.
fn leaves(
    object: &str,
    given: &[String],
    mapping: &Mapping,
) -> Result<Vec<(String, String)>, Error> {
    let under = format!("{object}.");
    let mut paths: Vec<&str> = Vec::new();
    for (path, _) in mapping.fields() {
        let Some(rest) = path.strip_prefix(&under) else {
            continue;
        };
        if rest.contains('.') {
            return Err(Error::unsupported(
                "flatten of an object that holds another object is not supported yet",
            ));
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return Err(Error::unsupported(
            "flatten takes an object field of the mapping",
        ));
    }
    if !given.is_empty() && given.len() != paths.len() {
        return Err(Error::unsupported(
            "flatten needs one name for each field of the object",
        ));
    }
    Ok(paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let name = given.get(i).map_or_else(
                || path.strip_prefix(&under).unwrap_or(path).to_owned(),
                Clone::clone,
            );
            ((*path).to_owned(), name)
        })
        .collect())
}

/// `sel` with each `Flatten` placeholder replaced by its leaf columns, and each field that
/// names a flattened leaf pointing at it.
pub(crate) fn expand(sel: &Select, mapping: &Mapping) -> Result<Select, Error> {
    let mut all = Vec::new();
    for (object, given) in &sel.flatten {
        all.push(leaves(object, given, mapping)?);
    }
    let mut out = sel.clone();
    out.flatten.clear();
    out.items = Vec::new();
    for item in &sel.items {
        match item {
            Item::Flatten(i) => {
                for (path, name) in all.get(*i).into_iter().flatten() {
                    out.items
                        .push(Item::Field(path.clone(), Some(name.clone())));
                }
            }
            Item::Field(n, alias) if mapping.field(n).is_none() => {
                let hit = all.iter().flatten().find(|(_, name)| name == n);
                match hit {
                    Some((path, name)) => out.items.push(Item::Field(
                        path.clone(),
                        alias.clone().or_else(|| Some(name.clone())),
                    )),
                    None => out.items.push(item.clone()),
                }
            }
            other => out.items.push(other.clone()),
        }
    }
    Ok(out)
}
