//! A search pipeline's phase results processors: the normalization-processor
//! and the score-ranker-processor of the neural-search plugin, which fuse a
//! `hybrid` query's sub-query scores ([`crate::fusion`]).
//!
//! Ported from `NormalizationProcessorFactory`, `ScoreNormalizationFactory`,
//! `ScoreCombinationFactory` and `ScoreCombinationUtil` at 3.10.0, with their
//! messages (fixtures/compat/hybrid/hybrid-refusals.json), and from
//! `RRFProcessorFactory` and `RRFScoreNormalizer`
//! (fixtures/compat/hybrid/hybrid-rrf-config.json).

use oss_doc::mapping::json::Json;

use crate::fusion::{Combination, Fusion, Normalization};
use crate::search_pipeline::{Refused, invalid, unsupported};

const NAME: &str = "normalization-processor";
const RANKER: &str = "score-ranker-processor";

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
        if kind != NAME && kind != RANKER {
            // ALLOC: error path; one message.
            return Err(invalid(format!(
                "No processor type exists with name [{kind}] in [phase_results_processors]"
            )));
        }
        if found.is_some() {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "more than one phase results processor, [{kind}]"
            )));
        }
        found = Some(if kind == RANKER {
            ranker(config)?
        } else {
            fusion(config)?
        });
    }
    Ok(found)
}

/// Checks the keys a processor of type `name` may hold and refuses
/// `ignore_failure`.
fn checked(config: &Json, name: &str, keys: &[&str]) -> Result<(), Refused> {
    let Json::Obj(members) = config else {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(invalid(format!("processor [{name}] must be an object")));
    };
    let unknown: Vec<&str> = members
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| !keys.contains(k))
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        .collect();
    if !unknown.is_empty() {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(Refused::Parse(format!(
            "processor [{name}] doesn't support one or more provided configuration parameters: [{}]",
            unknown.join(", ")
        )));
    }
    if matches!(config.get("ignore_failure"), Some(Json::Bool(true))) {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(unsupported(&format!(
            "[ignore_failure] on processor [{name}]"
        )));
    }
    Ok(())
}

fn fusion(config: &Json) -> Result<Fusion, Refused> {
    checked(config, NAME, KEYS)?;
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
fn block<'a>(value: &'a Json, what: &str, kind: &str) -> Result<Technique<'a>, Refused> {
    let wrong = |property: &str, wanted: &str, found: &Json| Refused::Property {
        // ALLOC: error path; three short strings.
        processor: kind.to_owned(),
        property: property.to_owned(),
        reason: format!(
            "[{property}] property isn't a {wanted}, but of type [{}]",
            java_type(found)
        ),
    };
    let Json::Obj(members) = value else {
        return Err(wrong(what, "map", value));
    };
    let technique = match value.get("technique") {
        None => None,
        Some(Json::Str(s)) => Some(s.as_str()),
        Some(other) => return Err(wrong("technique", "string", other)),
    };
    let params: &[(String, Json)] = match value.get("parameters") {
        None => &[],
        Some(Json::Obj(p)) => p,
        Some(other) => return Err(wrong("parameters", "map", other)),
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
    let (technique, params) = block(value, "normalization", NAME)?;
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
    let (technique, params) = block(value, "combination", NAME)?;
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

/// The `score-ranker-processor`: reciprocal rank fusion, with `combination`
/// holding the technique (only `rrf`), a `rank_constant` and `parameters`
/// with `weights`.
fn ranker(config: &Json) -> Result<Fusion, Refused> {
    checked(
        config,
        RANKER,
        &["combination", "tag", "description", "ignore_failure"],
    )?;
    let mut out = Fusion {
        rank_constant: Some(DEFAULT_RANK_CONSTANT),
        ..Fusion::default()
    };
    let Some(combination) = config.get("combination") else {
        return Ok(out);
    };
    let (technique, params) = block(combination, "combination", RANKER)?;
    if let Some(name) = technique.filter(|t| *t != "rrf") {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(argument(format!(
            "provided combination technique is not supported by [{RANKER}], supported technique is [rrf], got [{name}]"
        )));
    }
    // The constant is read before the weights, as the plugin builds its
    // normalisation technique first.
    if let Some(value) = combination.get("rank_constant") {
        out.rank_constant = Some(rank_constant(value)?);
    }
    if params.iter().any(|(k, _)| k != "weights") {
        return Err(argument(
            "provided parameter for combination technique is not supported. supported parameters are [weights]",
        ));
    }
    if let Some((_, value)) = params.first() {
        out.weights = weights(value)?;
    }
    Ok(out)
}

/// What `rank_constant` is when the processor sets none.
const DEFAULT_RANK_CONSTANT: i32 = 60;

/// `RRFScoreNormalizer.resolveRankConstant`: the value spelled as Java's
/// `Integer.decode` reads it (a JSON number or a string), between 1 and 10000.
fn rank_constant(value: &Json) -> Result<i32, Refused> {
    let spelled = match value {
        Json::Num(n) | Json::Str(n) => n.as_str(),
        _ => "",
    };
    let Some(constant) = java_decode(spelled) else {
        return Err(argument("parameter [rank_constant] must be an integer"));
    };
    if !(1..=10_000).contains(&constant) {
        // ALLOC: compiled once a search that names the pipeline; bounded by its definition (at most 1 MiB).
        return Err(argument(format!(
            "rank constant must be in the interval between 1 and 10000, submitted rank constant: {constant}"
        )));
    }
    Ok(constant)
}

/// `Integer.decode`: an optional sign, then decimal, `0x`/`0X`/`#` hex or a
/// leading `0` octal, within an `i32`.
fn java_decode(text: &str) -> Option<i32> {
    let (negative, rest) = match text.as_bytes().first()? {
        b'-' => (true, text.get(1..)?),
        b'+' => (false, text.get(1..)?),
        _ => (false, text),
    };
    let (radix, digits) = if let Some(h) = rest
        .strip_prefix("0x")
        .or_else(|| rest.strip_prefix("0X"))
        .or_else(|| rest.strip_prefix('#'))
    {
        (16, h)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (8, rest.get(1..)?)
    } else {
        (10, rest)
    };
    if digits.is_empty() || digits.starts_with(['-', '+']) {
        return None;
    }
    let magnitude = i64::from_str_radix(digits, radix).ok()?;
    let signed = if negative {
        magnitude.checked_neg()?
    } else {
        magnitude
    };
    i32::try_from(signed).ok()
}

#[cfg(test)]
mod tests {
    use super::java_decode;

    #[test]
    fn java_decode_follows_integer_decode() {
        let accepted = [
            ("20", 20),
            ("-5", -5),
            ("+5", 5),
            ("0", 0),
            ("-0", 0),
            ("0x1F", 31),
            ("0X1f", 31),
            ("#1F", 31),
            ("-0x10", -16),
            ("010", 8),
            ("2147483647", i32::MAX),
            ("-2147483648", i32::MIN),
        ];
        for (text, want) in accepted {
            assert_eq!(java_decode(text), Some(want), "{text}");
        }
        for text in [
            "",
            "-",
            "+",
            "0x",
            "#",
            "0x-1",
            "+-5",
            "--5",
            "08",
            "2147483648",
            "10.5",
            "1e2",
            "x",
        ] {
            assert_eq!(java_decode(text), None, "{text:?}");
        }
    }
}
