//! docs/specs/query-percolate-highlight AC-2 in part: the names of a
//! percolated document's highlighted fields. Compiled only under `#[cfg(test)]`.

use super::*;

fn node(prefix: Option<&str>) -> Node {
    Node {
        slot_field: "_percolator_document_slot".to_owned(),
        prefix: prefix.map(str::to_owned),
        field: "query".to_owned(),
        documents: vec!["{}".to_owned(), "{}".to_owned()],
    }
}

#[test]
fn a_field_is_named_by_its_slot_and_percolate_only_when_there_are_several() {
    assert_eq!(put_name(&node(None), true, 0, "msg"), "msg");
    assert_eq!(put_name(&node(None), false, 3, "msg"), "3_msg");
    assert_eq!(put_name(&node(Some("a")), true, 0, "msg"), "a_msg");
    assert_eq!(put_name(&node(Some("a")), false, 2, "msg"), "a_2_msg");
}

struct Pins(bool);

struct Nothing;

impl oss_ext::analyzer::Analyze for Nothing {
    fn analyze(&self, _: &str) -> Result<Vec<oss_ext::analyzer::Token>, oss_ext::CallError> {
        Ok(Vec::new())
    }
}

impl crate::pinned::PinnedTokens for Pins {
    fn tokens(&self, _: &str, _: &str) -> Result<Vec<oss_ext::analyzer::Token>, String> {
        Ok(Vec::new())
    }

    fn modules(&self) -> Vec<(String, Arc<dyn oss_ext::analyzer::Analyze>)> {
        if self.0 {
            vec![("p".to_owned(), Arc::new(Nothing))]
        } else {
            Vec::new()
        }
    }
}

#[test]
fn a_pinned_index_and_an_oversized_document_are_refused_before_the_response() {
    let small = vec!["{}".to_owned()];
    assert!(refuse_before(None, &small).is_ok());
    assert!(refuse_before(Some(&Pins(false)), &small).is_ok());
    let pinned = refuse_before(Some(&Pins(true)), &small).expect_err("pinned");
    assert_eq!(pinned.status, 400);
    assert!(format!("{:?}", pinned.failure).contains("pins an analyzer"));
    let edge = vec!["x".repeat(MAX_ANALYZED_OFFSET)];
    assert!(refuse_before(None, &edge).is_ok());
    let big = vec!["x".repeat(MAX_ANALYZED_OFFSET + 1)];
    let over = refuse_before(None, &big).expect_err("oversized");
    assert_eq!(over.status, 400);
    assert!(format!("{:?}", over.failure).contains("1,000,000 bytes"));
}
