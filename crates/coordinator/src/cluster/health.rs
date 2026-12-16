//! Judging cluster health from what the shard heads say.
//!
//! Nothing here relocates or initialises, and there are no replicas: a
//! shard is `owned` by a node holding its lease, `dormant` (nobody writes it
//! now; the next write activates it, which is not a fault) or `unservable`
//! (its head could not be read), and only the last makes an index red.
//! Yellow is a writer holding commits back for want of copies, as its lease
//! says (docs/specs/ebs-settings): the copies the cluster wants are missing,
//! stock's meaning; it occurs only under the copy gate's `enforce`.

/// A cluster's or index's status, worst last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// Nothing is wrong.
    #[default]
    Green,
    /// Every shard can be served, and some lack the copies wanted.
    Yellow,
    /// Something could not be read.
    Red,
}

impl Status {
    /// The word the status is reported as.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Red => "red",
        }
    }
}

/// What a shard head said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadRead {
    /// The head could not be read.
    Unreadable,
    /// No head, or a head with no owner.
    Unowned,
    /// A head with an owner, and whether the owner still holds it.
    Owned {
        /// Whether the owner's lease still holds the shard.
        held: bool,
    },
}

/// What the heads of one index said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexInput {
    /// The index's descriptor could not be read.
    Unreadable,
    /// There is no such index.
    Missing,
    /// Each live shard and what its head said.
    Shards(Vec<(u32, HeadRead)>),
}

/// How a shard is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShardState {
    /// A node holds its lease.
    Owned,
    /// Nobody writes it now; the next write activates it.
    Dormant,
    /// Its head could not be read.
    Unservable,
}

/// An index's shard counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Live shards.
    pub shards: usize,
    /// Owned and dormant shards.
    pub active: usize,
    /// Dormant shards.
    pub dormant: usize,
    /// Shards whose head could not be read.
    pub unservable: usize,
    /// Shards a writer holds back short of copies.
    pub short: usize,
}

/// One index's health.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexHealth {
    /// The index's status.
    pub status: Status,
    /// Its shard counts.
    pub counts: Counts,
    /// Each shard's state, when asked for.
    pub per_shard: Vec<(u32, ShardState)>,
}

/// The cluster's health.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// The cluster's status.
    pub status: Status,
    /// Live nodes.
    pub nodes: usize,
    /// Owned and dormant shards of the indices asked about.
    pub active_shards: usize,
    /// Dormant shards.
    pub dormant_shards: usize,
    /// Shards whose head could not be read.
    pub unservable_shards: usize,
    /// Shards writers hold back short of copies: of the indices asked
    /// about, or every writer's without an index.
    pub short_shards: usize,
    /// The first index asked about that does not exist.
    pub missing: Option<String>,
    /// Each index asked about, in the order asked.
    pub indices: Vec<(String, IndexHealth)>,
}

/// A `wait_for_nodes` condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeCondition {
    /// One of `=`, `>=`, `>`, `<=`, `<`.
    pub operator: &'static str,
    /// The count compared against.
    pub count: i32,
}

impl NodeCondition {
    /// Reads `N`, `>=N`, `>N`, `<=N`, `<N` or `ge(N)`, `gt(N)`, `le(N)`,
    /// `lt(N)`; nothing for anything else.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim();
        let (operator, number) = if let Some(rest) = t.strip_prefix(">=") {
            (">=", rest)
        } else if let Some(rest) = t.strip_prefix("<=") {
            ("<=", rest)
        } else if let Some(rest) = t.strip_prefix('>') {
            (">", rest)
        } else if let Some(rest) = t.strip_prefix('<') {
            ("<", rest)
        } else if let Some(rest) = function_form(t, "ge") {
            (">=", rest)
        } else if let Some(rest) = function_form(t, "gt") {
            (">", rest)
        } else if let Some(rest) = function_form(t, "le") {
            ("<=", rest)
        } else if let Some(rest) = function_form(t, "lt") {
            ("<", rest)
        } else {
            ("=", t)
        };
        let count = number.trim().parse().ok()?;
        Some(Self { operator, count })
    }

    /// Whether `nodes` satisfies the condition.
    #[must_use]
    pub fn satisfied_by(&self, nodes: usize) -> bool {
        let nodes = i64::try_from(nodes).unwrap_or(i64::MAX);
        let count = i64::from(self.count);
        match self.operator {
            ">=" => nodes >= count,
            ">" => nodes > count,
            "<=" => nodes <= count,
            "<" => nodes < count,
            _ => nodes == count,
        }
    }
}

fn function_form<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

/// A refusal's text.
fn message(text: &str) -> Option<String> {
    // ALLOC: one message.
    Some(text.to_owned())
}

/// The parameters a health request carries that can be refused.
#[derive(Clone, Copy, Debug)]
pub struct Params<'a> {
    /// Whether the request is `_cat/health`.
    pub cat: bool,
    /// The cat table's own refusal, if it has one.
    pub cat_unsupported: Option<&'a str>,
    /// `wait_for_status`.
    pub wait_for_status: Option<&'a str>,
    /// `wait_for_active_shards`.
    pub wait_for_active_shards: Option<&'a str>,
    /// `wait_for_events`.
    pub wait_for_events: Option<&'a str>,
    /// `level`.
    pub level: &'a str,
    /// Whether the request names an index (shards are counted only for those).
    pub indexed: bool,
}

/// Why a health request is refused, in the shell's words; nothing for an
/// accepted one.
#[must_use]
pub fn refuse(params: &Params<'_>) -> Option<String> {
    if params.cat
        && let Some(unsupported) = params.cat_unsupported
    {
        return message(unsupported);
    }
    if !params.indexed
        && let Ok(Some(ActiveShards::AtLeast(n))) = params
            .wait_for_active_shards
            .map(ActiveShards::parse)
            .transpose()
        && n > 0
    {
        return message(
            "wait_for_active_shards with a count needs an index: counting the active shards of the \
             whole cluster would read every shard, so name an index, use `all` or 0, or wait for a status",
        );
    }
    if !matches!(params.level, "cluster" | "indices" | "shards") {
        return message("level must be 'cluster', 'indices' or 'shards'");
    }
    None
}

/// The priorities `wait_for_events` names.
const PRIORITIES: [&str; 6] = ["immediate", "urgent", "high", "normal", "low", "languid"];

/// Why a health parameter has a value stock rejects, in stock's words (a 400); nothing when
/// every value is one stock reads.
#[must_use]
pub fn invalid(params: &Params<'_>) -> Option<String> {
    if let Some(s) = params.wait_for_status
        && !["green", "yellow", "red"]
            .iter()
            .any(|k| k.eq_ignore_ascii_case(s))
    {
        // ALLOC: one message.
        return Some(format!(
            "No enum constant org.opensearch.cluster.health.ClusterHealthStatus.{}",
            s.to_uppercase()
        ));
    }
    if let Some(e) = params.wait_for_events
        && !PRIORITIES.iter().any(|k| k.eq_ignore_ascii_case(e))
    {
        // ALLOC: one message.
        return Some(format!(
            "No enum constant org.opensearch.common.Priority.{}",
            e.to_uppercase()
        ));
    }
    params
        .wait_for_active_shards
        .and_then(|a| ActiveShards::parse(a).err())
}

/// A `wait_for_active_shards` condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveShards {
    /// `all`: every shard asked about is active.
    All,
    /// A count: at least this many are.
    AtLeast(usize),
}

impl ActiveShards {
    /// Reads `all` or a count, with stock's words for what it rejects.
    ///
    /// # Errors
    ///
    /// The words of the 400.
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.eq_ignore_ascii_case("all") {
            return Ok(Self::All);
        }
        match text.trim().parse::<i64>() {
            // ALLOC: error path; one message.
            Ok(n) if n < 0 => Err("shard count cannot be a negative value".to_owned()),
            Ok(n) => Ok(Self::AtLeast(usize::try_from(n).unwrap_or(usize::MAX))),
            // ALLOC: error path; one message.
            Err(_) => Err(format!("cannot parse ActiveShardCount[{text}]")),
        }
    }
}

/// The shards writers hold back short of copies, as their leases say.
#[derive(Clone, Copy, Debug, Default)]
pub struct Short<'a> {
    /// Every live writer's count.
    pub total: usize,
    /// The count for each index asked about, in the order asked; missing
    /// entries are 0.
    pub per_index: &'a [usize],
}

/// What the leases say of indices on node disks (docs/specs/ebs-health):
/// a status for the cluster when no index is asked about, and one for each
/// index asked about, in the order asked; missing entries are green.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ebs<'a> {
    /// The cluster's, when no index is asked about.
    pub cluster: Status,
    /// Each index's, in the order asked.
    pub per_index: &'a [Status],
}

/// [`compute_with_short`] with nothing short.
#[must_use]
pub fn compute(
    nodes: Result<usize, ()>,
    inputs: &[(String, IndexInput)],
    per_shard: bool,
) -> Health {
    compute_with_short(nodes, inputs, per_shard, Short::default())
}

/// The health from the live node count (`Err` when it could not be read) and
/// what each index asked about said; `per_shard` keeps each shard's state.
/// A short index, or without an index any short writer, is yellow unless
/// red; its short shards count as unassigned.
#[must_use]
pub fn compute_with_short(
    nodes: Result<usize, ()>,
    inputs: &[(String, IndexInput)],
    per_shard: bool,
    short: Short<'_>,
) -> Health {
    compute_with_ebs(nodes, inputs, per_shard, short, Ebs::default())
}

/// [`compute_with_short`], with what the leases say of indices on node
/// disks: each index's status, or the cluster's without an index, is at
/// least `ebs`'s.
#[must_use]
pub fn compute_with_ebs(
    nodes: Result<usize, ()>,
    inputs: &[(String, IndexInput)],
    per_shard: bool,
    short: Short<'_>,
    ebs: Ebs<'_>,
) -> Health {
    let mut health = Health::default();
    match nodes {
        Ok(n) => health.nodes = n,
        // The control plane could not be read: that is the red that matters,
        // reported rather than thrown.
        Err(()) => {
            health.status = Status::Red;
            return health;
        }
    }
    if inputs.is_empty() && short.total > 0 {
        health.status = Status::Yellow;
        health.short_shards = short.total;
    }
    if inputs.is_empty() {
        health.status = health.status.max(ebs.cluster);
    }
    for (at, (name, input)) in inputs.iter().enumerate() {
        let mut each = IndexHealth::default();
        match input {
            IndexInput::Missing => {
                // ALLOC: one index name.
                health.missing = Some(name.clone());
                return health;
            }
            IndexInput::Unreadable => each.status = Status::Red,
            IndexInput::Shards(reads) => {
                each.counts.shards = reads.len();
                for (shard, read) in reads {
                    let state = match read {
                        HeadRead::Unreadable => {
                            each.counts.unservable = each.counts.unservable.saturating_add(1);
                            each.status = Status::Red;
                            ShardState::Unservable
                        }
                        HeadRead::Owned { held: true } => {
                            each.counts.active = each.counts.active.saturating_add(1);
                            ShardState::Owned
                        }
                        // Dormant, not unassigned: nobody writes it now.
                        HeadRead::Unowned | HeadRead::Owned { held: false } => {
                            each.counts.active = each.counts.active.saturating_add(1);
                            each.counts.dormant = each.counts.dormant.saturating_add(1);
                            ShardState::Dormant
                        }
                    };
                    if per_shard {
                        // ALLOC: one entry for each shard of an index asked about.
                        each.per_shard.push((*shard, state));
                    }
                }
            }
        }
        if each.status != Status::Red
            && let Some(&n) = short.per_index.get(at).filter(|n| **n > 0)
        {
            each.counts.short = n;
            each.status = Status::Yellow;
        }
        if let Some(&status) = ebs.per_index.get(at) {
            each.status = each.status.max(status);
        }
        health.short_shards = health.short_shards.saturating_add(each.counts.short);
        health.active_shards = health.active_shards.saturating_add(each.counts.active);
        health.dormant_shards = health.dormant_shards.saturating_add(each.counts.dormant);
        health.unservable_shards = health
            .unservable_shards
            .saturating_add(each.counts.unservable);
        health.status = health.status.max(each.status);
        // ALLOC: one entry for each index asked about.
        health.indices.push((name.clone(), each));
    }
    health
}

impl Health {
    /// Whether a wait is over: always for a missing index; otherwise when the
    /// node condition holds and, for a wait on status, the status is at
    /// least as good (green satisfies a wait for yellow).
    #[must_use]
    pub fn satisfied(
        &self,
        wait_for_status: Option<&str>,
        wait_for_nodes: Option<&NodeCondition>,
        wait_for_active: Option<ActiveShards>,
    ) -> bool {
        if self.missing.is_some() {
            return true;
        }
        if wait_for_nodes.is_some_and(|c| !c.satisfied_by(self.nodes)) {
            return false;
        }
        let active = match wait_for_active {
            None => true,
            Some(ActiveShards::All) => self.unservable_shards == 0,
            Some(ActiveShards::AtLeast(n)) => self.active_shards >= n,
        };
        // Red is the lowest status, so waiting for it is waiting for nothing;
        // green satisfies a wait for yellow.
        active
            && match wait_for_status {
                None => true,
                Some(s) if s.eq_ignore_ascii_case("red") => true,
                Some(s) if s.eq_ignore_ascii_case("yellow") => self.status <= Status::Yellow,
                Some(_) => self.status == Status::Green,
            }
    }
}
