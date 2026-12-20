//! `OSS_ROLES` and `OSS_NODE_ATTR_<NAME>`: the roles and the zone a node's
//! lease names.

impl super::NodeConfig {
    /// Whether the node takes writes: its lease names `ingest`.
    pub fn takes_writes(&self) -> bool {
        self.roles.contains(&"ingest")
    }
}

/// The roles a node can take.
const KNOWN: [&str; 2] = ["ingest", "search"];

/// Reads the role list: unset or empty is both roles, `none` alone is no
/// role, anything else is a comma list of known roles, in the order of
/// [`KNOWN`] and with repeats counted once.
pub(in crate::boot) fn read(value: Option<String>) -> Result<Vec<&'static str>, String> {
    let value = value.unwrap_or_default();
    let value = value.trim();
    if value.is_empty() {
        return Ok(KNOWN.to_vec());
    }
    let named: Vec<&str> = value.split(',').map(str::trim).collect();
    if named.contains(&"none") {
        return if named.len() == 1 {
            Ok(Vec::new())
        } else {
            Err("OSS_ROLES [none] cannot be listed beside another role".to_owned())
        };
    }
    if let Some(bad) = named.iter().find(|n| !KNOWN.contains(n)) {
        return Err(format!(
            "OSS_ROLES names [{bad}], not ingest, search or none"
        ));
    }
    Ok(KNOWN
        .iter()
        .copied()
        .filter(|k| named.contains(k))
        .collect())
}

/// The name the boot lookup answers node attribute `attribute` under:
/// stock's `node.attr.<attribute>` (from `opensearch.yml` or `-E`), and the
/// legacy variable, as `OSS_NODE_ATTR_<ATTRIBUTE>`, upper case, anything but
/// a letter or digit an underscore.
pub(in crate::boot) fn attribute_variable(attribute: &str) -> String {
    let name: String = attribute
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    // ALLOC: one name, at start.
    format!("OSS_NODE_ATTR_{name}")
}

/// The zone this node's lease names: its attribute (stock's
/// `node.attr.<attribute>`) for the attribute
/// [`oss_cluster::zones::attribute`] picks from the register's
/// `cluster.routing.allocation.awareness.attributes` (either form), else
/// `zone`; `None` when the node declares none or a blank one. Read at
/// start: a change to the awareness attributes takes a restart.
pub(in crate::boot) fn zone(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    use oss_cluster::zones::{AWARENESS_ATTRIBUTES, MAX_LIST_ENTRIES};
    // ALLOC: the awareness keys the register sets, at most MAX_LIST_ENTRIES, at start.
    let mut awareness = std::collections::BTreeMap::new();
    if let Some(list) = get(AWARENESS_ATTRIBUTES) {
        awareness.insert(AWARENESS_ATTRIBUTES.to_owned(), list);
    }
    for i in 0..MAX_LIST_ENTRIES {
        let key = format!("{AWARENESS_ATTRIBUTES}.{i}");
        let Some(name) = get(&key) else {
            break;
        };
        awareness.insert(key, name);
    }
    let attribute = oss_cluster::zones::attribute(&awareness);
    let value = get(&attribute_variable(attribute))?;
    oss_cluster::zones::normalise(Some(&value)).map(str::to_owned)
}
