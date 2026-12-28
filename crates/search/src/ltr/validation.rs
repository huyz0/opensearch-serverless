//! The stock `validation` block of a put, checked without a search: the
//! feature's template renders with `validation.params` and parses as a query.

use super::json::record;
use super::models::{Feature, Language};
use crate::dsl::query::parse_inner;
use crate::template::{Val, read_val};

/// The most bytes a rendered template may take.
const RENDER_LIMIT: usize = 64 << 10;

/// Renders and parses `feature` with `params_json`, the body's
/// `validation.params`. Field and mapping errors surface only at query time.
///
/// # Errors
///
/// The reason the feature would not build a query with these params.
pub fn check(feature: &Feature, params_json: &str) -> Result<(), String> {
    if feature.language == Language::Derived {
        return Ok(());
    }
    // ALLOC: one parse of the request's params, bounded by the body.
    let rec = record(params_json).map_err(|e| e.to_string())?;
    let mut p = rec.parser();
    p.next_token();
    // ALLOC: error path; one message.
    let params = read_val(&mut p, 0).map_err(|e| format!("{e:?}"))?;
    if !matches!(params, Val::Map(_)) {
        // ALLOC: error path; one message.
        return Err("[validation] [params] must be an object".to_owned());
    }
    let text = if feature.language == Language::Script {
        super::script_feature::query_text(&feature.template, &feature.params, &params)?
    } else {
        if let Some(missing) = feature.params.iter().find(|n| params.get(n).is_none()) {
            // ALLOC: error path; one message.
            return Err(format!("Missing required param(s): [{missing}]"));
        }
        crate::template::render(&feature.template, &params, RENDER_LIMIT)
            // ALLOC: error path; one message.
            .map_err(|e| format!("the template does not render: {e:?}"))?
    };
    // ALLOC: one parse of the rendered query, bounded by RENDER_LIMIT.
    let rec = record(&text).map_err(|e| format!("the template is not a query: {e}"))?;
    let mut p = rec.parser();
    parse_inner(&mut p)
        .map(|_| ())
        // ALLOC: error path; one message.
        .map_err(|e| format!("the template is not a query: {e:?}"))
}

#[cfg(test)]
mod tests {
    use super::check;
    use crate::ltr::models::{Feature, Language};

    fn feature(template: &str, params: &[&str], language: Language) -> Feature {
        Feature {
            name: "f".to_owned(),
            params: params.iter().map(|p| (*p).to_owned()).collect(),
            template: template.to_owned(),
            language,
        }
    }

    #[test]
    fn a_template_must_render_and_parse_with_the_validation_params() {
        let ok = feature(r#"{"match":{"title":"{{q}}"}}"#, &["q"], Language::Mustache);
        assert!(check(&ok, r#"{"q":"rambo"}"#).is_ok());
        assert!(check(&ok, "{}").is_err());
        let unknown = feature(r#"{"nope":{}}"#, &[], Language::Mustache);
        assert!(check(&unknown, "{}").is_err());
        assert!(check(&ok, "[1]").is_err());
    }

    #[test]
    fn a_script_feature_and_a_derived_one_are_checked_by_their_kind() {
        let script = feature(r#"{"source":"params.w * 2"}"#, &["w"], Language::Script);
        crate::painless_switch::set_native_compile(true);
        assert!(check(&script, r#"{"w":3}"#).is_ok());
        assert!(check(&script, "{}").is_err());
        let derived = feature("a * 2", &[], Language::Derived);
        assert!(check(&derived, "{}").is_ok());
    }
}
