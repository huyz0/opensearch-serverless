//! The `copy_to` parameter: the fields a value is copied into.

use super::error::MappingError;
use super::json::{Json, write_str};

/// The targets a field's `copy_to` names: one string, or a list of them.
pub(super) fn parse(name: &str, value: &Json, multi: bool) -> Result<Vec<String>, MappingError> {
    if multi {
        // ALLOC: error path; one message.
        return Err(MappingError::mapper_parsing(&format!(
            "copy_to in multi fields is not allowed. Found the copy_to in field [{name}] which is within a multi field."
        )));
    }
    let bad = || {
        // ALLOC: error path; one message.
        MappingError::unsupported(&format!(
            "[copy_to] on field [{name}] that is not a string or a list of strings"
        ))
    };
    let mut targets: Vec<String> = Vec::new();
    match value {
        // ALLOC: mapping parse path; one target a name, bounded by the mapping text.
        Json::Str(s) => targets.push(s.clone()),
        Json::Arr(items) => {
            for item in items {
                let Json::Str(s) = item else {
                    return Err(bad());
                };
                // ALLOC: mapping parse path; one target a name, bounded by the mapping text.
                targets.push(s.clone());
            }
        }
        Json::Null => {}
        _ => return Err(bad()),
    }
    Ok(targets)
}

/// The parameter as `toXContent` writes it: always a list.
pub(super) fn write(targets: &[String], out: &mut String) {
    if targets.is_empty() {
        return;
    }
    out.push_str(",\"copy_to\":[");
    for (i, t) in targets.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_str(out, t);
    }
    out.push(']');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_string_or_a_list_names_the_targets_and_is_written_as_a_list() {
        let one = parse("f", &Json::Str("a".into()), false).expect("one");
        let two = parse(
            "f",
            &Json::Arr(vec![Json::Str("a".into()), Json::Str("b.c".into())]),
            false,
        )
        .expect("two");
        assert_eq!(one, ["a"]);
        let mut out = String::new();
        write(&two, &mut out);
        assert_eq!(out, r#","copy_to":["a","b.c"]"#);
        assert_eq!(
            parse("f", &Json::Null, false).expect("null"),
            Vec::<String>::new()
        );
        assert!(parse("f", &Json::Bool(true), false).is_err());
        assert!(parse("f", &Json::Str("a".into()), true).is_err());
    }
}
