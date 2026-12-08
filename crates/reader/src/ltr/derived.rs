//! Derived features: a Lucene expression over the other features' scores and
//! the query's numeric `params`, as the stock plugin's `derived_expression`.

use lucene_expressions::js::{Expression, compile};

use crate::template::Val;

/// What a variable of a derived feature reads.
#[derive(Debug)]
enum Input {
    /// A numeric query param, constant for the search.
    Param(f64),
    /// The score of the feature at this ordinal of the row.
    Feature(usize),
}

/// A derived feature bound to one search's params.
#[derive(Debug)]
pub struct Derived {
    expression: Expression,
    inputs: Vec<Input>,
}

/// Compiles `template` and checks every variable is a feature of the set or a
/// declared param, and not both, as the stock plugin's `validate` does.
///
/// # Errors
///
/// The reason the expression does not compile or names something unknown.
pub fn validate(template: &str, features: &[&str], params: &[String]) -> Result<(), String> {
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    let expression = compile(template).map_err(|e| e.to_string())?;
    for variable in &expression.variables {
        let feature = features.contains(&variable.as_str());
        let param = params.iter().any(|p| p == variable);
        if feature && param {
            // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
            return Err(format!(
                "Variable [{variable}] is both a feature and a query param"
            ));
        }
        if !feature && !param {
            // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
            return Err(format!(
                "Unknown variable [{variable}]: it is neither a feature of the set nor a query param"
            ));
        }
    }
    Ok(())
}

/// Checks only that `template` compiles: a standalone feature's variables name
/// features of a set it has not joined yet.
///
/// # Errors
///
/// The reason the expression does not compile.
pub fn check_syntax(template: &str) -> Result<(), String> {
    // ALLOC: error path; one message.
    compile(template).map(|_| ()).map_err(|e| e.to_string())
}

impl Derived {
    /// Binds `template`'s variables: a name in `params` is the query's number
    /// (params first, as stock), any other is a feature of `names`.
    ///
    /// # Errors
    ///
    /// A bad expression, an unknown variable or a param that is not a number.
    pub fn bind(template: &str, names: &[&str], params: &Val) -> Result<Self, String> {
        // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
        let expression = compile(template).map_err(|e| e.to_string())?;
        // ALLOC: one input a variable of the expression, bounded by its text.
        let mut inputs = Vec::with_capacity(expression.variables.len());
        for variable in &expression.variables {
            if let Some(value) = params.get(variable) {
                let number = match value {
                    Val::Int(i) => *i as f64,
                    Val::Double(d) => *d,
                    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
                    _ => return Err(format!("Parameter [{variable}] should be a Double")),
                };
                inputs.push(Input::Param(number));
            } else if let Some(ordinal) = names.iter().position(|n| n == variable) {
                inputs.push(Input::Feature(ordinal));
            } else {
                // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
                return Err(format!("Unknown variable [{variable}]"));
            }
        }
        Ok(Self { expression, inputs })
    }

    /// The expression over `row`, where a feature that did not match counts 0.
    pub(crate) fn eval(&self, row: &[f32]) -> f32 {
        // ALLOC: one value a variable of the expression, bounded by its text.
        let columns: Vec<f64> = self
            .inputs
            .iter()
            .map(|input| match input {
                Input::Param(v) => *v,
                Input::Feature(i) => {
                    let v = row.get(*i).copied().unwrap_or(f32::NAN);
                    if v.is_nan() { 0.0 } else { f64::from(v) }
                }
            })
            // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
            .collect();
        self.expression
            .evaluate_row(&columns)
            .map_or(0.0, |v| v as f32)
    }
}

#[cfg(test)]
mod tests {
    // ARITH: constant test values.
    #![allow(clippy::arithmetic_side_effects)]

    use super::{Derived, validate};
    use crate::template::Val;

    fn params(entries: &[(&str, f64)]) -> Val {
        Val::Map(
            entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Val::Double(*v)))
                .collect(),
        )
    }

    #[test]
    fn an_expression_reads_features_and_numeric_params() {
        let d = Derived::bind(
            "title * 2 + boost",
            &["title", "views"],
            &params(&[("boost", 0.5)]),
        )
        .expect("binds");
        assert!((d.eval(&[3.0, 9.0]) - 6.5).abs() < 1e-6);
        // a feature that did not match counts 0
        assert!((d.eval(&[f32::NAN, 9.0]) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_param_that_is_not_a_number_or_an_unknown_variable_is_refused() {
        let text = Val::Map(vec![("boost".to_owned(), Val::Str("x".to_owned()))]);
        assert!(Derived::bind("boost", &["a"], &text).is_err());
        assert!(Derived::bind("nope", &["a"], &params(&[])).is_err());
        assert!(Derived::bind("1 +", &["a"], &params(&[])).is_err());
    }

    #[test]
    fn validation_wants_each_variable_to_be_a_feature_or_a_param_not_both() {
        let declared = ["boost".to_owned()];
        assert!(validate("a + boost", &["a"], &declared).is_ok());
        assert!(validate("a + c", &["a"], &declared).is_err());
        assert!(validate("a + boost", &["a", "boost"], &declared).is_err());
        assert!(validate("a +", &["a"], &declared).is_err());
    }
}
