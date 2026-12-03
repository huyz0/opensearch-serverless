//! Which member of an alias a document API acts on, as core resolves it.
//!
//! Ported from `IndexNameExpressionResolver.concreteIndices` at 3.10.0: a
//! write goes to the alias's write index, or its only index when it marks
//! none; a get needs an alias of one index.

use oss_format::AliasRecord;
use oss_rest::Exception;
use oss_writer::bulk::Purpose;

/// The member of `alias` a document API acts on for `purpose`.
///
/// # Errors
///
/// Core's `illegal_argument_exception` for an alias of several indexes
/// that marks no write index (a write), or of several indexes (a read).
pub(crate) fn member<'a>(
    alias: &'a AliasRecord<'_>,
    purpose: Purpose,
) -> Result<&'a str, Exception> {
    match purpose {
        Purpose::Write => alias.writes_to().ok_or_else(|| no_write_index(&alias.name)),
        Purpose::Read => match alias.indices.as_slice() {
            [only] => Ok(only.as_ref()),
            several => Err(several_indexes(&alias.name, several)),
        },
    }
}

fn no_write_index(name: &str) -> Exception {
    // ALLOC: error path; one message.
    let reason = format!(
        "no write index is defined for alias [{name}]. The write index may be explicitly disabled using is_write_index=false or the alias points to multiple indices without one being designated as a write index"
    );
    Exception::new("illegal_argument_exception", reason)
}

fn several_indexes<S: AsRef<str>>(name: &str, indices: &[S]) -> Exception {
    // ALLOC: error path; the members' names joined.
    let names: Vec<&str> = indices.iter().map(AsRef::as_ref).collect();
    // ALLOC: error path; one message.
    let reason = format!(
        "alias [{name}] has more than one index associated with it [{}], can't execute a single index op",
        names.join(", ")
    );
    Exception::new("illegal_argument_exception", reason)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    fn alias(indices: &[&'static str], write: Option<&'static str>) -> AliasRecord<'static> {
        let mut record = AliasRecord::new("a", indices);
        record.write_member = write.map(Cow::Borrowed);
        record
    }

    #[test]
    fn a_write_goes_to_the_write_index_or_the_only_index() {
        assert_eq!(member(&alias(&["x"], None), Purpose::Write), Ok("x"));
        assert_eq!(
            member(&alias(&["x", "y"], Some("y")), Purpose::Write),
            Ok("y")
        );
        let e = member(&alias(&["x", "y"], None), Purpose::Write).unwrap_err();
        assert_eq!(e.kind(), "illegal_argument_exception");
        assert!(
            e.reason()
                .starts_with("no write index is defined for alias [a]."),
            "{e:?}"
        );
    }

    #[test]
    fn a_read_needs_an_alias_of_one_index() {
        assert_eq!(member(&alias(&["x"], None), Purpose::Read), Ok("x"));
        let e = member(&alias(&["x", "y"], Some("y")), Purpose::Read).unwrap_err();
        assert_eq!(
            e.reason(),
            "alias [a] has more than one index associated with it [x, y], can't execute a single index op"
        );
    }
}
