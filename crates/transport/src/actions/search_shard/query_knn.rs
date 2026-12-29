//! The k-NN plugin's `knn` query and `script_score`, read as a 3.10.0 Java
//! coordinator writes them in a forwarded search: `KNNQueryBuilderParser`'s
//! `streamInput` (k-NN 3.10.0.0, every feature on), and
//! `ScriptScoreQueryBuilder(StreamInput)` with `Script(StreamInput)`.

use crate::stream::Input;

use super::Refusal;
use super::query::{Budget, Node, double, node, read_float};

/// A `knn` query.
#[derive(Debug, Clone, PartialEq)]
pub struct Knn {
    /// The vector field.
    pub field: String,
    /// The query vector.
    pub vector: Vec<f32>,
    /// `k`, unset for a radial search.
    pub k: Option<i32>,
    /// The `filter` query.
    pub filter: Option<Box<Node>>,
    /// `ignore_unmapped`, when written.
    pub ignore_unmapped: Option<bool>,
    /// A radial search's `max_distance`.
    pub max_distance: Option<f32>,
    /// A radial search's `min_score`.
    pub min_score: Option<f32>,
    /// `method_parameters`, by name, in the order written.
    pub method_parameters: Vec<(String, Generic)>,
    /// `rescore`: the oversample factor and whether it is on.
    pub rescore: Option<(f32, bool)>,
    /// `expand_nested_docs`, when written.
    pub expand_nested: Option<bool>,
    /// The size a radial search asks of each shard: the search's own.
    pub size: Option<i32>,
}

/// A `script_score` query.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptScore {
    /// The query whose hits are scored.
    pub query: Box<Node>,
    /// The script's language, when written.
    pub lang: Option<String>,
    /// The script's source.
    pub source: String,
    /// The script's options.
    pub options: Vec<(String, Generic)>,
    /// The script's params.
    pub params: Vec<(String, Generic)>,
    /// `min_score`.
    pub min_score: Option<f32>,
}

/// A value `readGenericValue` gives, of the kinds a script's params or a
/// method parameter hold.
#[derive(Debug, Clone, PartialEq)]
pub enum Generic {
    /// `null`.
    Null,
    /// A string.
    Str(String),
    /// An int.
    Int(i32),
    /// A long.
    Long(i64),
    /// A float.
    Float(f32),
    /// A double.
    Double(f64),
    /// A boolean.
    Bool(bool),
    /// A list.
    List(Vec<Generic>),
    /// A map, in the order written.
    Map(Vec<(String, Generic)>),
}

/// The most nesting of lists and maps in a generic value.
const GENERIC_DEPTH: usize = 8;

/// `readGenericValue`, for the kinds [`Generic`] holds.
fn generic(input: &mut Input<'_>, depth: usize, budget: &mut Budget) -> Result<Generic, Refusal> {
    budget.generics(1)?;
    let tag = input.byte("a generic value tag")?;
    let nested = |depth: usize| {
        depth
            .checked_sub(1)
            .ok_or(Refusal::TooLarge("generic value nesting"))
    };
    Ok(match tag {
        0xFF => Generic::Null,
        0 => Generic::Str(input.string("a generic value")?),
        1 => Generic::Int(input.int("a generic value")?),
        2 => Generic::Long(input.long("a generic value")?),
        3 => Generic::Float(read_float(input, "a generic value")?),
        4 => Generic::Double(double(input, "a generic value")?),
        5 => Generic::Bool(input.bool("a generic value")?),
        7 => {
            let depth = nested(depth)?;
            let count = input.count(1, "a generic list")?;
            // ALLOC: at most the bytes left, checked by `count`.
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                out.push(generic(input, depth, budget)?);
            }
            Generic::List(out)
        }
        // 9 is a `LinkedHashMap`, 10 a `HashMap`: both read in the order written.
        9 | 10 => Generic::Map(entries(input, nested(depth)?, budget)?),
        _ => {
            return Err(Refusal::Unsupported(
                "a generic value other than a string, number, boolean, list or map",
            ));
        }
    })
}

/// A map's entries: a count, then a string key and a generic value each.
fn entries(
    input: &mut Input<'_>,
    depth: usize,
    budget: &mut Budget,
) -> Result<Vec<(String, Generic)>, Refusal> {
    let count = input.count(2, "map entries")?;
    // ALLOC: at most the bytes left, checked by `count`.
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let key = input.string("a map key")?;
        out.push((key, generic(input, depth, budget)?));
    }
    Ok(out)
}

/// `readOptionalBoolean`: 0 false, 1 true, 2 unset.
fn optional_bool(input: &mut Input<'_>, what: &'static str) -> Result<Option<bool>, Refusal> {
    match input.byte(what)? {
        0 => Ok(Some(false)),
        1 => Ok(Some(true)),
        2 => Ok(None),
        _ => Err(Refusal::Unsupported(
            "an optional boolean other than 0, 1 or 2",
        )),
    }
}

fn optional_float(input: &mut Input<'_>, what: &'static str) -> Result<Option<f32>, Refusal> {
    if input.bool(what)? {
        Ok(Some(read_float(input, what)?))
    } else {
        Ok(None)
    }
}

/// `KNNQueryBuilderParser.streamInput` after the boost and name.
pub(super) fn knn(input: &mut Input<'_>, budget: &mut Budget) -> Result<Knn, Refusal> {
    let field = input.string("a knn field")?;
    let count = input.count(4, "a knn vector")?;
    // ALLOC: at most the bytes left, checked by `count`.
    let mut vector = Vec::with_capacity(count);
    for _ in 0..count {
        vector.push(read_float(input, "a knn vector")?);
    }
    let k = if input.bool("knn k")? {
        Some(input.int("knn k")?)
    } else {
        None
    };
    let filter = if input.bool("a knn filter")? {
        // ALLOC: one box a filter, bounded by the query clauses.
        Some(Box::new(node(input, budget)?))
    } else {
        None
    };
    let ignore_unmapped = optional_bool(input, "knn ignore_unmapped")?;
    let max_distance = optional_float(input, "knn max_distance")?;
    let min_score = optional_float(input, "knn min_score")?;
    // ALLOC: empty until a parameter is read, at most the bytes left.
    let mut method_parameters = Vec::new();
    if input.bool("knn method_parameters")? {
        // `MethodParameter.values()` as k-NN 3.10.0.0 lists them: each
        // name, then its value or null. A later k-NN that adds one writes
        // more pairs, so this reads only the pinned version.
        for _ in ["ef_search", "nprobes"] {
            let name = input.string("a method parameter")?;
            match generic(input, GENERIC_DEPTH, budget)? {
                Generic::Null => {}
                value => method_parameters.push((name, value)),
            }
        }
        // A count of the engine's own parameters: Java's REST parser
        // accepts none, so only an empty one has been seen and read.
        if input.vint("knn engine method parameters")? != 0 {
            return Err(Refusal::Unsupported("knn engine method parameters"));
        }
    }
    let rescore = match optional_float(input, "knn rescore")? {
        Some(factor) => Some((factor, input.bool("knn rescore enabled")?)),
        None => None,
    };
    let expand_nested = optional_bool(input, "knn expand_nested_docs")?;
    let size = if input.bool("knn size")? {
        Some(input.vint("knn size")?)
    } else {
        None
    };
    Ok(Knn {
        field,
        vector,
        k,
        filter,
        ignore_unmapped,
        max_distance,
        min_score,
        method_parameters,
        rescore,
        expand_nested,
        size,
    })
}

/// `ScriptScoreQueryBuilder(StreamInput)` after the boost and name.
pub(super) fn script_score(
    input: &mut Input<'_>,
    budget: &mut Budget,
) -> Result<ScriptScore, Refusal> {
    // ALLOC: one box the scored query, bounded by the query clauses.
    let query = Box::new(node(input, budget)?);
    // `ScriptType`: 0 inline, 1 stored.
    if input.vint("a script type")? != 0 {
        return Err(Refusal::Unsupported("a stored script"));
    }
    let lang = input.optional_string("a script lang")?;
    let source = input.string("a script source")?;
    let mut map =
        |input: &mut Input<'_>, what: &'static str| match generic(input, GENERIC_DEPTH, budget)? {
            Generic::Map(entries) => Ok(entries),
            // ALLOC: empty, no heap.
            Generic::Null => Ok(Vec::new()),
            _ => Err(Refusal::Unsupported(what)),
        };
    let options = map(input, "script options that are not a map")?;
    let params = map(input, "script params that are not a map")?;
    let min_score = optional_float(input, "script_score min_score")?;
    Ok(ScriptScore {
        query,
        lang,
        source,
        options,
        params,
        min_score,
    })
}
