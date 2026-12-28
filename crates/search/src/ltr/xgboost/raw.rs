//! The stock LTR plugin's `model/xgboost+json+raw`: the file XGBoost's
//! `save_model` writes as JSON, with split features named by `feature_names`.

use std::collections::HashMap;

use super::{Forest, MAX_TREES, ModelError, Objective, Tree, Xgboost, at, each_field, numbers};
use crate::dsl::tokens::{Kind, Parser};

/// One tree's arrays, before its feature indexes are named in the set.
#[derive(Default)]
struct RawTree {
    left: Vec<f32>,
    right: Vec<f32>,
    index: Vec<f32>,
    condition: Vec<f32>,
    default_left: Vec<f32>,
    weights: Vec<f32>,
}

pub(super) fn parse(p: &mut Parser<'_>, features: &[String]) -> Result<Xgboost, ModelError> {
    let mut learner = None;
    let mut missing_as_zero = false;
    each_field(p, |name, p| {
        match (name, p.current_token()) {
            ("learner", Some(Kind::StartObject)) => learner = Some(learner_of(p)?),
            ("missing_as_zero", Some(Kind::Bool)) => missing_as_zero = p.text() == "true",
            _ => p.skip_children(),
        }
        Ok(())
    })?;
    let learner = learner.ok_or_else(|| ModelError::new("the XGBoost model has no [learner]"))?;
    forest(learner, features, missing_as_zero)
}

struct Learner {
    names: Vec<String>,
    types: Vec<String>,
    objective: Option<String>,
    trees: Vec<RawTree>,
}

fn learner_of(p: &mut Parser<'_>) -> Result<Learner, ModelError> {
    // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
    let mut learner = Learner {
        names: Vec::new(),
        types: Vec::new(),
        objective: None,
        // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
        trees: Vec::new(),
    };
    each_field(p, |name, p| {
        match (name, p.current_token()) {
            ("feature_names", Some(Kind::StartArray)) => learner.names = strings(p)?,
            ("feature_types", Some(Kind::StartArray)) => learner.types = strings(p)?,
            ("objective", Some(Kind::StartObject)) => each_field(p, |name, p| {
                if name == "name" && p.current_token() == Some(Kind::String) {
                    // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
                    learner.objective = Some(p.text().to_owned());
                } else {
                    p.skip_children();
                }
                Ok(())
            })?,
            ("gradient_booster", Some(Kind::StartObject)) => each_field(p, |name, p| {
                if name == "model" && p.current_token() == Some(Kind::StartObject) {
                    each_field(p, |name, p| {
                        if name == "trees" {
                            learner.trees = trees(p)?;
                        } else {
                            p.skip_children();
                        }
                        Ok(())
                    })
                } else {
                    p.skip_children();
                    Ok(())
                }
            })?,
            _ => p.skip_children(),
        }
        Ok(())
    })?;
    Ok(learner)
}

fn strings(p: &mut Parser<'_>) -> Result<Vec<String>, ModelError> {
    // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
    let mut out = Vec::new();
    loop {
        match p.next_token() {
            Some(Kind::EndArray) => return Ok(out),
            // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
            Some(Kind::String) => out.push(p.text().to_owned()),
            _ => return Err(at(p, "expected a string in the array")),
        }
    }
}

fn trees(p: &mut Parser<'_>) -> Result<Vec<RawTree>, ModelError> {
    if p.current_token() != Some(Kind::StartArray) {
        return Err(at(p, "expected the array of trees"));
    }
    // ALLOC: bounded by the definition and MAX_TREES.
    let mut out = Vec::new();
    let most = super::super::MAX_DEFINITION_BYTES;
    while p.next_token() == Some(Kind::StartObject) {
        if out.len() >= MAX_TREES {
            // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
            return Err(ModelError::new(format!(
                "the XGBoost model has more than {MAX_TREES} trees"
            )));
        }
        let mut tree = RawTree::default();
        each_field(p, |name, p| {
            match name {
                "left_children" => tree.left = numbers(p, most)?,
                "right_children" => tree.right = numbers(p, most)?,
                "split_indices" => tree.index = numbers(p, most)?,
                "split_conditions" => tree.condition = numbers(p, most)?,
                "default_left" => tree.default_left = numbers(p, most)?,
                "base_weights" => tree.weights = numbers(p, most)?,
                _ => p.skip_children(),
            }
            Ok(())
        })?;
        out.push(tree);
    }
    Ok(out)
}

fn objective(name: &str) -> Result<Objective, ModelError> {
    match name {
        "binary:logitraw" | "rank:ndcg" | "rank:map" | "rank:pairwise" | "reg:linear" => {
            Ok(Objective::Margin)
        }
        "binary:logistic" | "reg:logistic" => Ok(Objective::StockLogistic),
        // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
        other => Err(ModelError::new(format!(
            "Objective [{other}] is not a valid XGBoost objective"
        ))),
    }
}

fn forest(
    learner: Learner,
    features: &[String],
    missing_as_zero: bool,
) -> Result<Xgboost, ModelError> {
    let objective = objective(
        learner
            .objective
            .as_deref()
            .ok_or_else(|| ModelError::new("the XGBoost model has no objective"))?,
    )?;
    if learner.names.len() != learner.types.len() {
        return Err(ModelError::new(
            "the XGBoost model's feature_names and feature_types differ in length",
        ));
    }
    if learner.types.iter().any(|t| t != "float") {
        return Err(ModelError::new(
            "the XGBoost model's feature_types must all be float",
        ));
    }
    // ALLOC: one borrowed name and ordinal per feature, at most MAX_FEATURES.
    let ordinals = features
        .iter()
        .map(String::as_str)
        .zip(0i32..)
        .collect::<HashMap<_, _>>();
    // ALLOC: one ordinal per model feature, bounded by the definition.
    let mapped = learner
        .names
        .iter()
        .map(|name| {
            ordinals.get(name.as_str()).copied().ok_or_else(|| {
                // ALLOC: bounded by the definition, at most MAX_DEFINITION_BYTES.
                ModelError::new(format!(
                    "the XGBoost feature [{name}] is not in the feature set"
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if learner.trees.is_empty() {
        return Err(ModelError::new("the XGBoost model has no trees"));
    }
    // ALLOC: one root per tree, capped at MAX_TREES. Nodes share one set of arrays.
    let mut roots = Vec::new();
    let mut nodes = Tree::default();
    for raw in &learner.trees {
        let tree = tree_of(raw, &mapped)?;
        tree.check(features.len())?;
        let base = i32::try_from(nodes.left.len())
            .map_err(|_| ModelError::new("too many XGBoost nodes"))?;
        roots.push(nodes.left.len());
        let shift = |child: i32| {
            if child < 0 {
                child
            } else {
                child.saturating_add(base)
            }
        };
        nodes.left.extend(tree.left.iter().map(|&c| shift(c)));
        nodes.right.extend(tree.right.iter().map(|&c| shift(c)));
        nodes.index.extend_from_slice(&tree.index);
        nodes.value.extend_from_slice(&tree.value);
        nodes.default_left.extend_from_slice(&tree.default_left);
    }
    Ok(Xgboost {
        forest: Forest::Dump { nodes, roots },
        base_margin: 0.0,
        objective,
        missing_as_zero: Some(missing_as_zero),
    })
}

/// A tree whose split indexes are the set's ordinals and whose leaves hold
/// their `base_weights`, as the stock parser reads it.
fn tree_of(raw: &RawTree, mapped: &[i32]) -> Result<Tree, ModelError> {
    let n = raw.left.len();
    if [
        raw.right.len(),
        raw.index.len(),
        raw.condition.len(),
        raw.default_left.len(),
        raw.weights.len(),
    ]
    .iter()
    .any(|&len| len != n)
    {
        return Err(ModelError::new(
            "an XGBoost tree's node arrays differ in length",
        ));
    }
    let mut tree = Tree::default();
    for node in 0..n {
        let (left, right) = (raw.left[node] as i32, raw.right[node] as i32);
        let split = left != -1 && right != -1;
        tree.left.push(if split { left } else { -1 });
        tree.right.push(if split { right } else { -1 });
        if split {
            let named = usize::try_from(raw.index[node] as i32)
                .ok()
                .and_then(|i| mapped.get(i).copied())
                .ok_or_else(|| ModelError::new("an XGBoost split names an unknown feature"))?;
            tree.index.push(named);
            tree.value.push(raw.condition[node]);
        } else {
            tree.index.push(0);
            tree.value.push(raw.weights[node]);
        }
        tree.default_left.push(raw.default_left[node] == 1.0);
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    // ARITH: constant test bounds and reference scores.
    #![allow(clippy::arithmetic_side_effects)]

    use crate::ltr::tests::{close, parse};

    /// A saved model with `feature_names` `[f3, f2]`: one split on `f2` (index 1)
    /// below 1, the left leaf 2 and the right leaf 5, and a second tree of one leaf, 0.5.
    fn model(objective: &str, extra: &str, types: &str) -> String {
        format!(
            r#"{{{extra}"learner":{{"feature_names":["f3","f2"],"feature_types":{types},
"objective":{{"name":"{objective}"}},"learner_model_param":{{"base_score":"0.9"}},
"gradient_booster":{{"name":"gbtree","model":{{"trees":[
{{"left_children":[1,-1,-1],"right_children":[2,-1,-1],"split_indices":[1,0,0],
"split_conditions":[1.0,7.0,7.0],"default_left":[1,0,0],"base_weights":[0.0,2.0,5.0]}},
{{"left_children":[-1],"right_children":[-1],"split_indices":[0],
"split_conditions":[9.0],"default_left":[0],"base_weights":[0.5]}}]}}}}}}}}"#
        )
    }

    const FLOATS: &str = r#"["float","float"]"#;

    #[test]
    fn a_saved_model_scores_by_named_features_and_base_weights() {
        let m = parse(
            "model/xgboost+json+raw",
            &model("reg:linear", "", FLOATS),
            3,
        )
        .expect("ok");
        // f2 is the second feature of the set; base_score is ignored.
        assert!(close(m.score(&[0.0, 0.0, 0.0]), 2.5));
        assert!(close(m.score(&[0.0, 1.0, 0.0]), 5.5));
        // a missing value follows default_left
        assert!(close(m.score(&[0.0, f32::NAN, 0.0]), 2.5));
    }

    #[test]
    fn missing_as_zero_and_the_sigmoid_follow_the_stock_parser() {
        let doc = model("binary:logistic", r#""missing_as_zero":true,"#, FLOATS);
        let m = parse("model/xgboost+json+raw", &doc, 3).expect("ok");
        let want = 1.0 / (1.0 + (-2.5f32).exp());
        assert!(close(m.score(&[0.0, f32::NAN, 0.0]), want));
    }

    #[test]
    fn a_bad_saved_model_is_refused() {
        let bad = |doc: String| parse("model/xgboost+json+raw", &doc, 3).is_err();
        assert!(bad(model("reg:squarederror", "", FLOATS)));
        assert!(bad(model("reg:linear", "", r#"["float","int"]"#)));
        assert!(bad(model("reg:linear", "", r#"["float"]"#)));
        assert!(bad("{}".to_owned()));
        // a feature name the set lacks
        let doc = model("reg:linear", "", FLOATS).replace("\"f3\"", "\"nope\"");
        assert!(bad(doc));
    }
}
