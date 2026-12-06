//! `StoredFeatureNormalizers` in stock OpenSearch LTR 3.10.0.0, for uploaded and stored models.

use oss_reader::ltr::models::FeatureNormalization;
use serde_json::{Map, Value};

use super::objects::Reason;

pub(super) fn visit(
    value: Option<&Value>,
    ordinal: impl Fn(&str) -> Option<usize>,
    mut entry: impl FnMut(&str, FeatureNormalization, &str, [(&str, f32); 2]),
) -> Result<(), Reason> {
    let Some(value) = value else {
        return Ok(());
    };
    let map = value
        .as_object()
        .ok_or_else(|| "[feature_normalizers] must be an object".to_owned())?;
    for (name, definition) in map {
        let position =
            ordinal(name).ok_or_else(|| format!("normalizer names unknown feature [{name}]"))?;
        let (kind, arguments) = definition
            .as_object()
            .filter(|m| m.len() == 1)
            .and_then(|m| m.iter().next())
            .ok_or_else(|| format!("feature [{name}] needs one normalizer type"))?;
        let (first, second) = match kind.as_str() {
            "standard" => ("mean", "standard_deviation"),
            "min_max" => ("minimum", "maximum"),
            _ => return Err(format!("unknown feature normalizer [{kind}]")),
        };
        let fields = arguments
            .as_object()
            .filter(|m| m.len() == 2)
            .ok_or_else(|| format!("normalizer [{kind}] needs [{first}] and [{second}]"))?;
        let number = |field: &str| {
            fields
                .get(field)
                .and_then(|v| {
                    v.as_f64()
                        .map(|n| n as f32)
                        .or_else(|| v.as_str()?.parse::<f32>().ok())
                })
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("normalizer [{kind}] needs a finite [{field}]"))
        };
        let offset = number(first)?;
        let upper = number(second)?;
        let divisor = if kind == "min_max" {
            upper - offset
        } else {
            upper
        };
        if divisor <= 0.0 {
            return Err(format!(
                "normalizer [{kind}] for [{name}] needs a positive range or standard deviation"
            ));
        }
        entry(
            name,
            FeatureNormalization {
                ordinal: position,
                offset,
                divisor,
            },
            kind,
            [(first, offset), (second, upper)],
        );
    }
    Ok(())
}

pub(super) fn canonical(
    value: Option<&Value>,
    names: &[String],
) -> Result<Map<String, Value>, Reason> {
    let mut out = Map::new();
    visit(
        value,
        |name| names.iter().position(|f| f == name),
        |name, _, kind, fields| {
            // ALLOC: two numeric parameters and one wrapper per supplied normalizer.
            let data: Map<String, Value> = fields
                .into_iter()
                .map(|(k, v)| {
                    let shortest = v.to_string().parse::<f64>().unwrap_or(f64::from(v));
                    (k.to_owned(), Value::from(shortest))
                })
                .collect();
            let wrapper = Map::from_iter([(kind.to_owned(), Value::Object(data))]);
            out.insert(name.to_owned(), Value::Object(wrapper));
        },
    )?;
    Ok(out)
}
