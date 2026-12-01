//! The classic algorithms `_train`, `_train_predict` and `_execute` name. Only the sample
//! calculator `_execute` runs here; every other algorithm is refused by name.

/// The function names stock accepts in a path, lower case.
const FUNCTIONS: [&str; 23] = [
    "linear_regression",
    "kmeans",
    "ad_libsvm",
    "sample_algo",
    "local_sample_calculator",
    "fit_rcf",
    "batch_rcf",
    "anomaly_localization",
    "rcf_summarize",
    "logistic_regression",
    "metrics_correlation",
    "text_embedding",
    "sparse_tokenize",
    "sparse_encoding",
    "text_similarity",
    "question_answering",
    "text_image_embedding",
    "multi_modal",
    "remote",
    "agent",
    "tool",
    "regression",
    "clustering",
];

/// Whether `name` is a function name stock knows.
#[must_use]
pub fn known(name: &str) -> bool {
    FUNCTIONS.iter().any(|f| f.eq_ignore_ascii_case(name))
}

/// Why a calculation was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The operation is none of `sum`, `max`, `min`: stock's `details` text.
    Operation,
    /// The input is missing or not a list of numbers.
    Input,
}

/// The sample calculator's `operation` over `input`.
///
/// # Errors
/// An operation other than `sum`, `max` or `min`, or an empty input for `max` or `min`.
pub fn calculate(operation: &str, input: &[f64]) -> Result<f64, Refusal> {
    match operation.to_ascii_lowercase().as_str() {
        "sum" => Ok(input.iter().sum()),
        "max" => input.iter().copied().reduce(f64::max).ok_or(Refusal::Input),
        "min" => input.iter().copied().reduce(f64::min).ok_or(Refusal::Input),
        _ => Err(Refusal::Operation),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_known_in_any_case() {
        assert!(known("kmeans") && known("KMEANS") && known("local_sample_calculator"));
        assert!(!known("nope") && !known(""));
    }

    #[test]
    fn the_calculator_sums_and_orders() {
        let d = [1.0, 2.0, 3.0];
        assert_eq!(calculate("sum", &d), Ok(6.0));
        assert_eq!(calculate("MAX", &d), Ok(3.0));
        assert_eq!(calculate("min", &d), Ok(1.0));
        assert_eq!(calculate("sum", &[]), Ok(0.0));
    }

    #[test]
    fn the_calculator_refuses_what_it_cannot_do() {
        assert_eq!(calculate("nope", &[1.0]), Err(Refusal::Operation));
        assert_eq!(calculate("max", &[]), Err(Refusal::Input));
        assert_eq!(calculate("min", &[]), Err(Refusal::Input));
    }
}
