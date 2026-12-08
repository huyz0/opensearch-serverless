//! `model/ranklib` rankers whose files are text, not an XML ensemble:
//! Coordinate Ascent, AdaRank, Linear Regression, RankBoost and the neural
//! rankers RankNet, LambdaRank and ListNet, as RankLib's `loadFromString`
//! reads them and its `eval` scores them. A feature id is 1-based; a
//! feature that did not match counts 0.

use super::{MAX_FEATURES, ModelError};

/// A parsed text ranker.
#[derive(Debug)]
pub enum Text {
    /// `sum(weight * x[feature])`, plus a constant for Linear Regression.
    Weighted {
        constant: f64,
        terms: Vec<(usize, f64)>,
    },
    /// RankBoost: `sum(weight * (x[feature] > threshold))`.
    Boost(Vec<(usize, f64, f64)>),
    /// RankNet, LambdaRank and ListNet.
    Net(Net),
}

/// A feed-forward network with logistic units.
#[derive(Debug)]
pub struct Net {
    /// The vector index each input reads.
    inputs: Vec<usize>,
    /// One entry per layer after the input: each neuron's weights from the
    /// previous layer's neurons in order, then its bias weight.
    layers: Vec<Vec<Vec<f64>>>,
}

fn bad(reason: &str) -> ModelError {
    ModelError::new(reason)
}

/// Whether `name` (the file's first header line) is a text ranker.
pub(super) fn is_text(name: &str) -> bool {
    matches!(
        name,
        "Coordinate Ascent"
            | "AdaRank"
            | "Linear Regression"
            | "RankBoost"
            | "RankNet"
            | "LambdaRank"
            | "ListNet"
    )
}

/// The lines that are not blank and not `##` headers, trimmed.
fn body_lines(definition: &str) -> impl Iterator<Item = &str> {
    definition
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("##"))
}

fn fid(text: &str, features: usize) -> Result<usize, ModelError> {
    let id: usize = text
        .parse()
        .map_err(|_| bad("a RankLib feature id is not a number"))?;
    if id == 0 || id > features {
        // ALLOC: error path; one message.
        return Err(ModelError::new(format!(
            "the RankLib feature id [{id}] is not in 1..{features}"
        )));
    }
    Ok(id.saturating_sub(1))
}

fn number(text: &str) -> Result<f64, ModelError> {
    let value: f64 = text
        .parse()
        .map_err(|_| bad("a RankLib weight is not a number"))?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(bad("a RankLib weight is not finite"))
    }
}

/// `key:value` pairs as RankLib's `KeyValuePair`: text after the last `#`
/// is a comment, the key is before the first `:` and the value after the last.
fn pairs(line: &str) -> Result<Vec<(&str, &str)>, ModelError> {
    let line = line.rsplit_once('#').map_or(line, |(head, _)| head.trim());
    // ALLOC: one pair a token of the line, bounded by the definition.
    line.split(' ')
        .filter(|t| !t.is_empty())
        .map(|t| {
            let (key, _) = t.split_once(':').ok_or_else(|| bad("expected key:value"))?;
            let (_, value) = t
                .rsplit_once(':')
                .ok_or_else(|| bad("expected key:value"))?;
            Ok((key, value))
        })
        // ALLOC: one pair a token, bounded by the definition size.
        .collect()
}

impl Text {
    pub(super) fn parse(name: &str, definition: &str, features: usize) -> Result<Self, ModelError> {
        if features > MAX_FEATURES {
            return Err(bad("the feature set is too large for this ranker"));
        }
        match name {
            "Coordinate Ascent" | "AdaRank" => {
                let line = body_lines(definition)
                    .next()
                    .ok_or_else(|| bad("the RankLib model has no weights"))?;
                // ALLOC: one term a pair of the line, bounded by the definition.
                let terms = pairs(line)?
                    .into_iter()
                    .map(|(k, v)| Ok((fid(k, features)?, number(v)?)))
                    .collect::<Result<Vec<_>, ModelError>>()?;
                Ok(Self::Weighted {
                    constant: 0.0,
                    terms,
                })
            }
            "Linear Regression" => {
                let line = body_lines(definition)
                    .next()
                    .ok_or_else(|| bad("the RankLib model has no weights"))?;
                let mut constant = 0.0;
                // ALLOC: one term a pair of the line, bounded by the definition.
                let mut terms = Vec::new();
                let all = pairs(line)?;
                let total = all.len();
                for (k, v) in all {
                    if k.parse::<i64>()
                        .map_err(|_| bad("a RankLib feature id is not a number"))?
                        == 0
                    {
                        constant = number(v)?;
                    } else {
                        terms.push((fid(k, features)?, number(v)?));
                    }
                }
                // RankLib sizes its feature array one short of the pairs: a
                // file without the constant pair does not load.
                if terms.len().saturating_add(1) != total {
                    return Err(bad(
                        "a Linear Regression model needs one constant [0:weight]",
                    ));
                }
                Ok(Self::Weighted { constant, terms })
            }
            "RankBoost" => {
                let line = body_lines(definition)
                    .next()
                    .ok_or_else(|| bad("the RankLib model has no rankers"))?;
                let line = line.rsplit_once('#').map_or(line, |(head, _)| head.trim());
                // ALLOC: one ranker a token of the line, bounded by the definition.
                let mut boost = Vec::new();
                for token in line.split(' ').filter(|t| !t.is_empty()) {
                    let mut parts = token.split(':');
                    let (Some(f), Some(t), Some(w)) = (parts.next(), parts.next(), parts.next())
                    else {
                        return Err(bad("a RankBoost ranker is feature:threshold:weight"));
                    };
                    boost.push((fid(f, features)?, number(t)?, number(w)?));
                }
                Ok(Self::Boost(boost))
            }
            _ => Net::parse(definition, features).map(Self::Net),
        }
    }

    pub(super) fn score(&self, vector: &[f32]) -> f32 {
        let at = |i: usize| {
            let x = vector.get(i).copied().unwrap_or(0.0);
            if x.is_nan() { 0.0 } else { x }
        };
        match self {
            Self::Weighted { constant, terms } => {
                let mut score = *constant;
                for (i, w) in terms {
                    score += w * f64::from(at(*i));
                }
                score as f32
            }
            Self::Boost(rankers) => {
                let mut score = 0.0;
                for (i, threshold, w) in rankers {
                    if f64::from(at(*i)) > *threshold {
                        score += w;
                    }
                }
                score as f32
            }
            Self::Net(net) => net.score(&at),
        }
    }
}

impl Net {
    fn parse(definition: &str, features: usize) -> Result<Self, ModelError> {
        // ALLOC: one entry a line of the definition.
        let lines: Vec<&str> = body_lines(definition).collect();
        let first = lines
            .first()
            .ok_or_else(|| bad("the RankLib model has no features line"))?;
        // ALLOC: one input a feature id of the first line.
        let inputs = first
            .split(' ')
            .map(|t| fid(t, features))
            .collect::<Result<Vec<_>, _>>()?;
        let hidden: usize = lines
            .get(1)
            .ok_or_else(|| bad("the RankLib model has no layer count"))?
            .parse()
            .map_err(|_| bad("the RankLib hidden layer count is not a number"))?;
        if hidden > lines.len() {
            return Err(bad("the RankLib model names more layers than it has lines"));
        }
        // Layer sizes: input (plus the bias), the hidden layers, one output.
        // ALLOC: one size a layer, at most the lines of the definition.
        let mut sizes = vec![inputs.len().saturating_add(1)];
        for i in 0..hidden {
            let n: usize = lines
                .get(2usize.saturating_add(i))
                .ok_or_else(|| bad("the RankLib model lacks a layer size"))?
                .parse()
                .map_err(|_| bad("a RankLib layer size is not a number"))?;
            if n == 0 || n > definition.len() {
                return Err(bad("a RankLib layer size is out of range"));
            }
            sizes.push(n);
        }
        sizes.push(1);
        // The weights of each neuron's out-links, as listed: out[layer][neuron].
        // ALLOC: one slot a neuron before the output layer; each needs a line, so bounded by the definition.
        let mut out: Vec<Vec<Option<&str>>> = sizes
            .iter()
            .take(sizes.len().saturating_sub(1))
            // ALLOC: sizes come from the header line, bounded by the definition.
            .map(|n| vec![None; *n])
            .collect();
        for line in lines.iter().skip(2usize.saturating_add(hidden)) {
            let mut parts = line.splitn(3, ' ');
            let layer: usize = parts
                .next()
                .and_then(|t| t.parse().ok())
                .ok_or_else(|| bad("a RankLib weight line starts with a layer number"))?;
            let neuron: usize = parts
                .next()
                .and_then(|t| t.parse().ok())
                .ok_or_else(|| bad("a RankLib weight line names a neuron"))?;
            let slot = out
                .get_mut(layer)
                .and_then(|l| l.get_mut(neuron))
                .ok_or_else(|| bad("a RankLib weight line names a neuron the network lacks"))?;
            *slot = Some(parts.next().unwrap_or(""));
        }
        // Each layer after the input: weights from the previous layer, then the bias.
        let last = sizes.len().saturating_sub(1);
        // ALLOC: one matrix a layer; sized by the layer sizes the definition names.
        let mut layers: Vec<Vec<Vec<f64>>> = Vec::with_capacity(last);
        for layer in 1..=last {
            let previous = if layer == 1 {
                inputs.len()
            } else {
                sizes[layer.saturating_sub(1)]
            };
            // ALLOC: one row a neuron, bounded by the weights present in the definition.
            layers.push(vec![vec![0.0; previous.saturating_add(1)]; sizes[layer]]);
        }
        // Out-link order: a neuron links to every neuron of the next layer; the
        // input layer's bias links to every neuron of every later layer.
        for (layer, row) in out.iter().enumerate() {
            for (neuron, listed) in row.iter().enumerate() {
                let text =
                    listed.ok_or_else(|| bad("the RankLib model lacks a neuron's weights"))?;
                let mut weights = text.split(' ').filter(|t| !t.is_empty());
                let is_bias = layer == 0 && neuron == inputs.len();
                let mut next = |target: usize, k: usize| -> Result<(), ModelError> {
                    let w = number(
                        weights
                            .next()
                            .ok_or_else(|| bad("a RankLib neuron lacks weights"))?,
                    )?;
                    let width = layers[target.saturating_sub(1)][k].len();
                    let slot = if is_bias {
                        width.saturating_sub(1)
                    } else {
                        neuron
                    };
                    layers[target.saturating_sub(1)][k][slot] = w;
                    Ok(())
                };
                if is_bias {
                    for (target, width) in sizes
                        .iter()
                        .enumerate()
                        .take(last.saturating_add(1))
                        .skip(1)
                    {
                        for k in 0..*width {
                            next(target, k)?;
                        }
                    }
                } else {
                    for k in 0..sizes[layer.saturating_add(1)] {
                        next(layer.saturating_add(1), k)?;
                    }
                }
            }
        }
        Ok(Self { inputs, layers })
    }

    fn score(&self, at: &dyn Fn(usize) -> f32) -> f32 {
        // ALLOC: one activation a neuron of the widest layer, per scored document.
        let mut act: Vec<f64> = self.inputs.iter().map(|i| f64::from(at(*i))).collect();
        for layer in &self.layers {
            // ALLOC: one activation a neuron of the layer, per scored document.
            let mut next = Vec::with_capacity(layer.len());
            for weights in layer {
                let mut wsum = 0.0;
                for (a, w) in act.iter().zip(weights) {
                    wsum += a * w;
                }
                wsum += 1.0 * weights.last().copied().unwrap_or(0.0);
                next.push(1.0 / (1.0 + (-wsum).exp()));
            }
            act = next;
        }
        act.first().copied().unwrap_or(0.0) as f32
    }
}
