//! A search pipeline's phase results processors: the normalization-processor
//! of the neural-search plugin, which fuses a `hybrid` query's sub-query
//! scores ([`crate::fusion`]).
//!
//! Ported from `NormalizationProcessorFactory`, `ScoreNormalizationFactory`,
//! `ScoreCombinationFactory` and `ScoreCombinationUtil` at 3.10.0, with their
//! messages (fixtures/compat/hybrid/hybrid-refusals.json).

use oss_doc::mapping::json::Json;

use crate::fusion::{Combination, Fusion, Normalization};
use crate::search_pipeline::{Refused, invalid, unsupported};

const NAME: &str = "normalization-processor";

/// What the processor's configuration may hold.
const KEYS: &[&str] = &[
    "normalization",
    "combination",
    "tag",
    "description",
    "ignore_failure",
];

fn argument(reason: impl Into<String>) -> Refused {
    Refused::Argument(reason.into())
}

/// Compiles a pipeline's `phase_results_processors`.
pub(crate) fn compile(items: &[Json]) -> Result<Option<Fusion>, Refused> {
    let mut found = None;
    for item in items {
        let Json::Obj(members) = item else {
            return Err(invalid("a processor must be an object of one type"));
        };
        let [(kind, config)] = members.as_slice() else {
            return Err(invalid("a processor must be an object of one type"));
        };
        if kind == "score-ranker-processor" {
            return Err(unsupported("search processor [score-ranker-processor]"));
        }
        if kind != NAME {
            // ALLOC: error path; one message.
            return Err(invalid(format!(
                "No processor type exists with name [{kind}] in [phase_results_processors]"
            )));
        }
        if found.is_some() {
            return Err(unsupported("more than one [normalization-processor]"));
        }
        found = Some(fusion(config)?);
    }
    Ok(found)
}

fn fusion(config: &Json) -> Result<Fusion, Refused> {
    let Json::Obj(members) = config else {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(invalid(format!("processor [{NAME}] must be an object")));
    };
    let unknown: Vec<&str> = members
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| !KEYS.contains(k))
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        .collect();
    if !unknown.is_empty() {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(Refused::Parse(format!(
            "processor [{NAME}] doesn't support one or more provided configuration parameters: [{}]",
            unknown.join(", ")
        )));
    }
    if matches!(config.get("ignore_failure"), Some(Json::Bool(true))) {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(unsupported(&format!(
            "[ignore_failure] on processor [{NAME}]"
        )));
    }
    let mut out = Fusion::default();
    if let Some(n) = config.get("normalization") {
        out.normalization = normalization(n)?;
    }
    if let Some(c) = config.get("combination") {
        (out.combination, out.weights) = combination(c, out.normalization)?;
    }
    Ok(out)
}

/// A technique's name and its parameters.
type Technique<'a> = (Option<&'a str>, &'a [(String, Json)]);

/// A technique block: its `technique` name and its `parameters` object.
fn block<'a>(value: &'a Json, what: &str) -> Result<Technique<'a>, Refused> {
    let Json::Obj(members) = value else {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(Refused::Parse(format!(
            "[{what}] property isn't a map, but of type [{}]",
            java_type(value)
        )));
    };
    let technique = match value.get("technique") {
        None => None,
        Some(Json::Str(s)) => Some(s.as_str()),
        Some(other) => {
            // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
            return Err(Refused::Parse(format!(
                "[technique] property isn't a string, but of type [{}]",
                java_type(other)
            )));
        }
    };
    let params: &[(String, Json)] = match value.get("parameters") {
        None => &[],
        Some(Json::Obj(p)) => p,
        Some(other) => {
            // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
            return Err(Refused::Parse(format!(
                "[parameters] property isn't a map, but of type [{}]",
                java_type(other)
            )));
        }
    };
    let _ = members;
    Ok((technique, params))
}

fn java_type(value: &Json) -> &'static str {
    match value {
        Json::Null => "null",
        Json::Bool(_) => "java.lang.Boolean",
        Json::Num(n) if n.contains(['.', 'e', 'E']) => "java.lang.Double",
        Json::Num(_) => "java.lang.Integer",
        Json::Str(_) => "java.lang.String",
        Json::Arr(_) => "java.util.ArrayList",
        Json::Obj(_) => "java.util.LinkedHashMap",
    }
}

fn normalization(value: &Json) -> Result<Normalization, Refused> {
    let (technique, params) = block(value, "normalization")?;
    let which = match technique.unwrap_or("min_max") {
        "min_max" => Normalization::MinMax,
        "l2" => Normalization::L2,
        _ => {
            return Err(argument(
                "provided normalization technique is not supported",
            ));
        }
    };
    if let Some((key, _)) = params.first() {
        let bounds = which == Normalization::MinMax
            && matches!(key.as_str(), "lower_bounds" | "upper_bounds");
        if bounds {
            return Err(unsupported("[min_max] normalization bounds"));
        }
        return Err(argument(
            "unrecognized parameters in normalization technique",
        ));
    }
    Ok(which)
}

fn combination(value: &Json, norm: Normalization) -> Result<(Combination, Vec<f32>), Refused> {
    let (technique, params) = block(value, "combination")?;
    let name = technique.unwrap_or("arithmetic_mean");
    let which = match name {
        "arithmetic_mean" => Combination::Arithmetic,
        "geometric_mean" => Combination::Geometric,
        "harmonic_mean" => Combination::Harmonic,
        "rrf" => {
            let norm = match norm {
                Normalization::MinMax => "min_max",
                Normalization::L2 => "l2",
            };
            // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
            return Err(argument(format!(
                "provided combination technique rrf is not supported for normalization technique {norm}. \
                 Supported techniques are: geometric_mean, arithmetic_mean, harmonic_mean"
            )));
        }
        _ => return Err(argument("provided combination technique is not supported")),
    };
    if params.iter().any(|(k, _)| k != "weights") {
        return Err(argument(
            "provided parameter for combination technique is not supported. supported parameters are [weights]",
        ));
    }
    let weights = match params.first() {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        None => Vec::new(),
        Some((_, value)) => weights(value)?,
    };
    Ok((which, weights))
}

/// `ScoreCombinationUtil.getWeights` and `validateWeights`.
fn weights(value: &Json) -> Result<Vec<f32>, Refused> {
    let numbers = || argument("parameter [weights] must be a collection of numbers");
    let Json::Arr(items) = value else {
        return Err(numbers());
    };
    // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Json::Num(n) = item else {
            return Err(numbers());
        };
        #[allow(clippy::cast_possible_truncation)]
        out.push(n.parse::<f64>().map_err(|_| numbers())? as f32);
    }
    // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
    let shown = || format!("{out:?}");
    if out.iter().any(|w| !(0.0..=1.0).contains(w)) {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(argument(format!(
            "all weights must be in range [0.0 ... 1.0], submitted weights: {}",
            shown()
        )));
    }
    let sum: f32 = out.iter().fold(0.0, |a, w| a + w);
    if (f64::from(sum) - 1.0).abs() > 0.01 {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(argument(format!(
            "sum of weights for combination must be equal to 1.0, submitted weights: {}",
            shown()
        )));
    }
    Ok(out)
}
