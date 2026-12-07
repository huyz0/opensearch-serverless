//! The stock LTR plugin's nested XGBoost tree dump.

use std::collections::HashMap;

use super::{
    Forest, MAX_DEPTH, MAX_TREES, ModelError, Objective, Tree, Xgboost, at, each_field, number,
};
use crate::dsl::tokens::{Kind, Parser};

pub(super) fn parse(p: &mut Parser<'_>, features: &[String]) -> Result<Xgboost, ModelError> {
    // ALLOC: one borrowed name and ordinal per feature, at most MAX_FEATURES.
    let ordinals = features
        .iter()
        .map(String::as_str)
        .zip(0i32..)
        .collect::<HashMap<_, _>>();
    let mut objective = Objective::Margin;
    let mut missing_as_zero = false;
    let mut trees = None;
    if p.current_token() == Some(Kind::StartArray) {
        trees = Some(tree_list(p, &ordinals)?);
    } else {
        each_field(p, |name, p| {
            match (name, p.current_token()) {
                ("splits", Some(Kind::StartArray)) if trees.is_none() => {
                    trees = Some(tree_list(p, &ordinals)?);
                }
                ("objective", Some(Kind::String)) => {
                    objective = match p.text() {
                        "binary:logitraw" | "rank:ndcg" | "rank:map" | "rank:pairwise"
                        | "reg:linear" => Objective::Margin,
                        "binary:logistic" | "reg:logistic" => Objective::StockLogistic,
                        _ => return Err(at(p, "unsupported XGBoost dump objective")),
                    };
                }
                ("missing_as_zero", Some(Kind::Bool)) => missing_as_zero = p.text() == "true",
                _ => return Err(at(p, "invalid field in XGBoost dump")),
            }
            Ok(())
        })?;
    }
    let forest = trees.ok_or_else(|| at(p, "the XGBoost dump has no trees"))?;
    Ok(Xgboost {
        forest,
        base_margin: 0.0,
        objective,
        missing_as_zero: Some(missing_as_zero),
    })
}

fn tree_list(p: &mut Parser<'_>, ordinals: &HashMap<&str, i32>) -> Result<Forest, ModelError> {
    // ALLOC: one root per tree, capped at MAX_TREES. Nodes share one set of arrays.
    let mut roots = Vec::new();
    let mut nodes = Tree::default();
    loop {
        match p.next_token() {
            Some(Kind::EndArray) if !roots.is_empty() => return Ok(Forest::Dump { nodes, roots }),
            Some(Kind::EndArray) => return Err(at(p, "the XGBoost dump has no trees")),
            Some(Kind::StartObject) if roots.len() < MAX_TREES => {
                roots.push(nodes.left.len());
                node(p, ordinals, &mut nodes, 1)?;
            }
            Some(Kind::StartObject) => return Err(at(p, "too many XGBoost dump trees")),
            _ => return Err(at(p, "expected a tree in the XGBoost dump")),
        }
    }
}

#[derive(Default)]
struct Fields {
    id: Option<i32>,
    leaf: Option<f32>,
    feature: Option<i32>,
    threshold: Option<f32>,
    yes: Option<i32>,
    no: Option<i32>,
    missing: Option<i32>,
    depth: Option<i32>,
    children: Option<[(i32, i32); 2]>,
}

fn integer(p: &Parser<'_>) -> Result<i32, ModelError> {
    if p.current_token() == Some(Kind::Number)
        && let Ok(value) = p.text().parse()
    {
        return Ok(value);
    }
    Err(at(p, "expected an integer in the XGBoost dump"))
}

fn finite(p: &Parser<'_>) -> Result<f32, ModelError> {
    let value = number(p)?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(at(p, "expected a finite number in the XGBoost dump"))
    }
}

fn node(
    p: &mut Parser<'_>,
    ordinals: &HashMap<&str, i32>,
    tree: &mut Tree,
    depth: usize,
) -> Result<(i32, i32), ModelError> {
    if depth > MAX_DEPTH {
        return Err(at(p, "the XGBoost dump tree is too deep"));
    }
    let slot = tree.left.len();
    let index = i32::try_from(slot).map_err(|_| at(p, "too many XGBoost dump nodes"))?;
    // ALLOC: five scalar entries per node, at most one node per object in the bounded definition.
    tree.left.push(-1);
    tree.right.push(-1);
    tree.index.push(0);
    tree.value.push(0.0);
    tree.default_left.push(false);
    let mut fields = Fields::default();
    each_field(p, |name, p| {
        match name {
            "nodeid" => fields.id = Some(integer(p)?),
            "leaf" => fields.leaf = Some(finite(p)?),
            "split" if p.current_token() == Some(Kind::String) => {
                fields.feature = Some(
                    *ordinals
                        .get(p.text())
                        .ok_or_else(|| at(p, "unknown XGBoost split feature"))?,
                );
            }
            "split_condition" => fields.threshold = Some(finite(p)?),
            "yes" => fields.yes = Some(integer(p)?),
            "no" => fields.no = Some(integer(p)?),
            "missing" => fields.missing = Some(integer(p)?),
            "depth" => fields.depth = Some(integer(p)?),
            "children"
                if fields.children.is_none() && p.current_token() == Some(Kind::StartArray) =>
            {
                let child_depth = depth.saturating_add(1);
                p.next_token();
                let yes = node(p, ordinals, tree, child_depth)?;
                p.next_token();
                let no = node(p, ordinals, tree, child_depth)?;
                if p.next_token() != Some(Kind::EndArray) {
                    return Err(at(p, "an XGBoost split needs two children"));
                }
                fields.children = Some([yes, no]);
            }
            _ => return Err(at(p, "invalid field in an XGBoost dump node")),
        }
        Ok(())
    })?;
    let id = fields
        .id
        .ok_or_else(|| at(p, "an XGBoost node needs a nodeid"))?;
    if let Some(value) = fields.leaf {
        if fields.children.is_some() {
            return Err(at(p, "an XGBoost leaf cannot have children"));
        }
        tree.value[slot] = value;
    } else {
        let Fields {
            feature: Some(feature),
            threshold: Some(threshold),
            yes: Some(yes),
            no: Some(no),
            depth: Some(_),
            children: Some([(left_id, left), (right_id, right)]),
            missing,
            ..
        } = fields
        else {
            return Err(at(p, "an XGBoost split is missing required fields"));
        };
        if left_id != yes
            || right_id != no
            || left_id == right_id
            || missing.is_some_and(|id| id != yes && id != no)
        {
            return Err(at(p, "an XGBoost split refers to invalid children"));
        }
        tree.left[slot] = left;
        tree.right[slot] = right;
        tree.index[slot] = feature;
        tree.value[slot] = threshold;
        tree.default_left[slot] = missing == Some(yes);
    }
    Ok((id, index))
}

#[cfg(test)]
mod stock_xgboost {
    // ARITH: constant test bounds and reference scores.
    #![allow(clippy::arithmetic_side_effects)]

    use super::{MAX_DEPTH, MAX_TREES};
    use crate::ltr::tests::{close, parse};

    const STOCK_SPLIT: &str = r#"{"nodeid":0,"depth":0,"split":"f2","split_condition":1,"yes":4,"no":8,"missing":8,
"children":[{"nodeid":4,"leaf":2},{"nodeid":8,"leaf":5}]}"#;

    #[test]
    fn stock_xgboost_dump_uses_named_features_and_missing_direction() {
        let model =
            parse("model/xgboost+json", &format!("[{STOCK_SPLIT}]"), 2).expect("stock dump");
        assert!(close(model.score(&[99.0, 0.0]), 2.0));
        assert!(close(model.score(&[0.0, 1.0]), 5.0));
        assert!(close(model.score(&[0.0, f32::NAN]), 5.0));
    }

    #[test]
    fn stock_xgboost_dump_envelope_applies_objective_and_missing_as_zero() {
        let model = parse(
        "model/xgboost+json",
        &format!(
            r#"{{"objective":"binary:logistic","missing_as_zero":true,"splits":[{STOCK_SPLIT}]}}"#
        ),
        2,
    )
    .expect("stock envelope");
        let missing = model.score(&[0.0, f32::NAN]);
        assert!(close(missing, 1.0 / (1.0 + (-2.0_f32).exp())));
        assert_eq!(missing, model.score(&[0.0, 0.0]));
        let margin = parse(
        "model/xgboost+json",
        &format!(
            r#"{{"splits":[{STOCK_SPLIT}],"objective":"rank:pairwise","missing_as_zero":false}}"#
        ),
        2,
    )
    .expect("stock ranking model");
        assert!(close(margin.score(&[0.0, f32::NAN]), 5.0));
    }

    #[test]
    fn stock_xgboost_dump_refuses_malformed_and_oversized_trees() {
        for definition in [
            "[]".to_owned(),
            "[1]".to_owned(),
            r#"[{"leaf":1}]"#.to_owned(),
            r#"[{"nodeid":0,"leaf":1e100}]"#.to_owned(),
            format!("[{}]", STOCK_SPLIT.replace("f2", "unknown")),
            format!(
                "[{}]",
                STOCK_SPLIT.replace(r#""missing":8"#, r#""missing":9"#)
            ),
            format!("[{}]", STOCK_SPLIT.replace(r#""yes":4"#, r#""yes":8"#)),
            format!("[{}]", STOCK_SPLIT.replace(r#""depth":0,"#, "")),
            format!(
                "[{}]",
                STOCK_SPLIT.replace(r#""nodeid":4"#, r#""nodeid":4.5"#)
            ),
            format!(
                "[{}]",
                STOCK_SPLIT.replace(r#""split":"f2""#, r#""split":12"#)
            ),
            format!(r#"{{"splits":[{STOCK_SPLIT}],"objective":"unknown"}}"#),
            format!(r#"{{"splits":[{STOCK_SPLIT}],"missing_as_zero":0}}"#),
        ] {
            assert!(
                parse("model/xgboost+json", &definition, 2).is_err(),
                "{definition}"
            );
        }
        let leaves = |n| format!("[{}]", vec![r#"{"nodeid":0,"leaf":1}"#; n].join(","));
        assert!(parse("model/xgboost+json", &leaves(MAX_TREES), 2).is_ok());
        assert!(parse("model/xgboost+json", &leaves(MAX_TREES + 1), 2).is_err());
        let deep = (1..=MAX_DEPTH).fold(r#"{"nodeid":1,"leaf":1}"#.to_owned(), |child, _| {
            format!(
                r#"{{"nodeid":1,"depth":0,"split":"f2","split_condition":1,"yes":1,"no":2,
            "children":[{child},{{"nodeid":2,"leaf":2}}]}}"#
            )
        });
        assert!(parse("model/xgboost+json", &format!("[{deep}]"), 2).is_err());
    }
}
