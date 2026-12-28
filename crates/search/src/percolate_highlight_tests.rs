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

fn plan_of(tag: &str) -> Plan {
    use crate::fetch::highlight::FieldPlan;
    use crate::fetch::highlight_parse::Options;
    Plan {
        query: Clause::Boolean(Box::default()),
        fields: vec![FieldPlan {
            name: "msg".into(),
            keyword: false,
            options: Options {
                pre_tag: tag.into(),
                post_tag: tag.into(),
                fragment_size: 100,
                number_of_fragments: 5,
                no_match_size: 0,
                score_ordered: false,
                html: false,
                require_field_match: true,
                word_boundary: false,
                query: None,
            },
            query: None,
            custom: None,
        }],
        percolate: None,
    }
}

fn sized(prefix: Option<&str>, lens: &[usize]) -> Node {
    Node {
        slot_field: "_percolator_document_slot".to_owned(),
        prefix: prefix.map(str::to_owned),
        field: "query".to_owned(),
        documents: lens.iter().map(|n| "x".repeat(*n)).collect(),
    }
}

#[test]
fn the_scratch_holds_every_percolates_fragments_until_the_hit_is_written() {
    let plan = plan_of("ab");
    let a = sized(Some("a"), &[100, 7, 50]);
    let b = sized(Some("b"), &[300]);
    let base = need(&plan, 40, std::iter::empty());
    assert_eq!(
        base,
        highlight::scratch_for(40, &plan) + scratch_bytes(40) * 3
    );
    // Each kept document holds 4 bytes a byte of text and of the widest tags.
    let kept = |len: usize| len * (2 + 2 + 1) * 4;
    let one = need(&plan, 40, [(&a, &[0u32, 2][..])].into_iter());
    assert_eq!(
        one,
        base + highlight::scratch_for(100, &plan) + kept(100) + kept(50)
    );
    // A slot no given document holds counts nothing.
    assert_eq!(need(&plan, 40, [(&a, &[0u32, 2, 9][..])].into_iter()), one);
    // Two percolates: every fragment kept, and the largest document's work.
    let both = need(
        &plan,
        40,
        [(&a, &[0u32, 2][..]), (&b, &[0u32][..])].into_iter(),
    );
    assert_eq!(
        both,
        base + highlight::scratch_for(300, &plan) + kept(100) + kept(50) + kept(300)
    );
}
