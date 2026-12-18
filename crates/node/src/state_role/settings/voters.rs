//! The voter and seed lists of `serverless.state.voters` and
//! `serverless.state.join`.

use oss_state::NodeId;

/// The voters of `text` (`id=node_id,...`).
///
/// # Errors
/// A pair that does not parse, a repeated id or node, an id of 0, or a
/// count other than 1, 3 or 5.
pub fn parse_voters(text: &str) -> Result<Vec<(NodeId, String)>, String> {
    let out = parse_pairs(text)?;
    if ![1, 3, 5].contains(&out.len()) {
        return Err(format!("{} voters; the group needs 1, 3 or 5", out.len()));
    }
    Ok(out)
}

/// The members of `text` (`id=node_id,...`) a joiner is pointed at: one to
/// seven.
///
/// # Errors
/// A pair that does not parse, a repeat, an id of 0, or a count outside 1
/// to 7.
pub fn parse_seeds(text: &str) -> Result<Vec<(NodeId, String)>, String> {
    let out = parse_pairs(text)?;
    if !(1..=7).contains(&out.len()) {
        return Err(format!("{} seeds; 1 to 7 are allowed", out.len()));
    }
    Ok(out)
}

fn parse_pairs(text: &str) -> Result<Vec<(NodeId, String)>, String> {
    let mut out: Vec<(NodeId, String)> = Vec::new();
    for pair in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (id, node) = pair
            .split_once('=')
            .ok_or_else(|| format!("[{pair}] is not id=node_id"))?;
        let id: NodeId = id
            .trim()
            .parse()
            .map_err(|_| format!("[{id}] is not a number"))?;
        let node = node.trim();
        if id == 0 || node.is_empty() || node.contains('/') {
            return Err(format!(
                "[{pair}] needs a non-zero id and a node id without '/'"
            ));
        }
        if out.iter().any(|(i, n)| *i == id || n == node) {
            return Err(format!("[{pair}] repeats a voter"));
        }
        // ALLOC: one entry a voter, once at start.
        out.push((id, node.to_owned()));
    }
    Ok(out)
}
