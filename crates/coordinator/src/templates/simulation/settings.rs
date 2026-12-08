//! Normalizes index settings in a preview and checks their names.

use oss_doc::mapping::json::{Json, MAX_DEPTH};

use super::{Refusal, bad, put, unsupported};

pub(super) fn overlay(
    into: &mut Vec<(String, Json)>,
    given: &[(String, Json)],
) -> Result<(), Refusal> {
    let prefixed = |(key, value): &(String, Json)| {
        (key == "index" && matches!(value, Json::Obj(_)))
            || key.starts_with("index.")
            || key.starts_with("archived.")
    };
    for (key, value) in given.iter().filter(|entry| prefixed(entry)) {
        write_setting(into, key, value, 0)?;
    }
    // Unprefixed replacements are applied after already-prefixed settings.
    for (key, value) in given.iter().filter(|entry| !prefixed(entry)) {
        write_setting(setting_object(into, "index"), key, value, 1)?;
    }
    Ok(())
}

fn setting_object<'a>(into: &'a mut Vec<(String, Json)>, key: &str) -> &'a mut Vec<(String, Json)> {
    let at = into
        .iter()
        .position(|(name, _)| name == key)
        .unwrap_or_else(|| {
            let at = into.len();
            // ALLOC: one path segment from the bounded template.
            into.push((key.to_owned(), Json::Obj(Vec::new())));
            at
        });
    let value = &mut into[at].1;
    if !matches!(value, Json::Obj(_)) {
        // ALLOC: an empty object for the new setting prefix.
        *value = Json::Obj(Vec::new());
    }
    match value {
        Json::Obj(members) => members,
        _ => unreachable!("the setting is an object"),
    }
}

fn write_setting(
    into: &mut Vec<(String, Json)>,
    key: &str,
    value: &Json,
    depth: usize,
) -> Result<(), Refusal> {
    if depth >= MAX_DEPTH {
        return Err(bad("template setting key has too many nested parts"));
    }
    if let Some((parent, remaining)) = key.split_once('.') {
        return write_setting(
            setting_object(into, parent),
            remaining,
            value,
            depth.saturating_add(1),
        );
    }
    match value {
        Json::Obj(children) => {
            if !children.is_empty() {
                let object = setting_object(into, key);
                for (name, value) in children {
                    write_setting(object, name, value, depth.saturating_add(1))?;
                }
            }
        }
        // ALLOC: at most one value per setting array element in the bounded input.
        Json::Arr(values) => put(
            into,
            key,
            // ALLOC: one scalar per element of the reserved array.
            Json::Arr(values.iter().map(setting_value).collect()),
        ),
        value => put(into, key, setting_value(value)),
    }
    Ok(())
}

fn setting_value(value: &Json) -> Json {
    match value {
        Json::Null => Json::Null,
        value => Json::Str(super::super::text_of(value)),
    }
}

pub(super) fn validate(
    settings: &[(String, Json)],
    template: &str,
    index: &str,
) -> Result<(), Refusal> {
    // ALLOC: one dotted key at a time, bounded by the source template.
    let mut path = String::new();
    validate_members(settings, &mut path, template, index)
}

fn validate_members(
    settings: &[(String, Json)],
    path: &mut String,
    template: &str,
    index: &str,
) -> Result<(), Refusal> {
    for (key, value) in settings {
        let old = path.len();
        if old != 0 {
            path.push('.');
        }
        path.push_str(key);
        if let Json::Obj(children) = value {
            validate_members(children, path, template, index)?;
        } else {
            validate_scalar(path, value, template, index)?;
        }
        path.truncate(old);
    }
    Ok(())
}

fn validate_scalar(path: &str, value: &Json, template: &str, index: &str) -> Result<(), Refusal> {
    let Json::Str(raw) = value else {
        return Err(unsupported("previewing this index setting shape"));
    };
    if matches!(
        path,
        "index.refresh_interval" | "index.periodic_flush_interval" | "index.search.idle.after"
    ) {
        let duration = crate::indices::time_value::parse(raw, path).map_err(bad)?;
        let (minimum_nanos, minimum_name) = if path == "index.search.idle.after" {
            (0, "0m")
        } else {
            (-1_000_000, "-1")
        };
        if duration.nanos() < minimum_nanos {
            // ALLOC: one error with the bounded setting name and value.
            let problem = format!(
                "failed to parse value [{raw}] for setting [{path}], must be >= [{minimum_name}]"
            );
            if path == "index.refresh_interval" {
                return Err(bad(problem));
            }
            return Err(invalid_template_setting(template, &problem));
        }
        return Ok(());
    }
    let minimum = match path {
        "index.number_of_shards"
        | "index.number_of_routing_shards"
        | "index.routing_partition_size"
        | "index.max_result_window"
        | "index.max_inner_result_window"
        | "index.max_rescore_window"
        | "index.analyze.max_token_count"
        | "index.highlight.max_analyzed_offset" => 1,
        "index.number_of_replicas"
        | "index.max_docvalue_fields_search"
        | "index.max_script_fields" => 0,
        _ => return Err(unsupported("previewing this index setting")),
    };
    let problem = match raw.parse::<i32>() {
        Ok(number) if path == "index.routing_partition_size" && number > 1 => {
            // ALLOC: one error with the prospective index and a bounded integer.
            return Err(bad(format!(
                "routing partition size [{number}] should be a positive number less than the number of shards [1] for [{index}]"
            )));
        }
        Ok(number) if number >= minimum => return Ok(()),
        // ALLOC: one error with the bounded setting name and value.
        Ok(_) => format!("Failed to parse value [{raw}] for setting [{path}] must be >= {minimum}"),
        // ALLOC: one error with the bounded setting name and value.
        Err(_) => format!("Failed to parse value [{raw}] for setting [{path}]"),
    };
    Err(invalid_template_setting(template, &problem))
}

fn invalid_template_setting(template: &str, problem: &str) -> Refusal {
    // ALLOC: one validation message with one template name, setting and value.
    Refusal::new(
        400,
        "invalid_index_template_exception",
        // ALLOC: one error with the bounded template name and validation reason.
        format!("index_template [{template}] invalid, cause [Validation Failed: 1: {problem};]"),
    )
}
