//! The statistics a test-side aggregation answers: percentiles and extended stats.

use serde_json::{Value, json};

/// The percentiles of a small sample as the t-digest answers it while every value is its own
/// centroid: the value whose centre the rank falls on, and a straight line between centres.
pub(super) fn percentiles(n: &[f64], percents: &Value) -> Value {
    let mut v = n.to_vec();
    v.sort_by(f64::total_cmp);
    let mut values = serde_json::Map::new();
    for p in percents.as_array().unwrap() {
        let p = p.as_f64().unwrap();
        let rank = p / 100.0 * v.len() as f64;
        let at = if v.is_empty() {
            Value::Null
        } else if rank <= 0.5 {
            json!(v[0])
        } else if rank >= v.len() as f64 - 0.5 {
            json!(v[v.len() - 1])
        } else {
            let x = rank - 0.5;
            let i = x.floor() as usize;
            json!(v[i] + (v[i + 1] - v[i]) * (x - i as f64))
        };
        values.insert(format!("{p:?}"), at);
    }
    json!({"values": values})
}

pub(super) fn extended_stats(n: &[f64]) -> Value {
    if n.is_empty() {
        return json!({"variance_population": null, "variance_sampling": null,
            "std_deviation_population": null, "std_deviation_sampling": null});
    }
    let count = n.len() as f64;
    let sum: f64 = n.iter().sum();
    let squares: f64 = n.iter().map(|x| x * x).sum();
    let top = squares - (sum * sum) / count;
    let pop = top / count;
    let samp = (n.len() > 1).then_some(top / (count - 1.0));
    json!({"variance_population": pop, "variance_sampling": samp,
        "std_deviation_population": pop.sqrt(), "std_deviation_sampling": samp.map(f64::sqrt)})
}
