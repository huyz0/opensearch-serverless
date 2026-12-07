use super::*;

#[test]
fn a_comma_list_or_encoded_name_is_checked_element_by_element() {
    let r = node_with(LOGS_RW);
    let search = |target: &str| send(&r, USER, "POST", target, Some("{}")).0;
    assert_ne!(search("/docs/_search"), 403);
    assert_eq!(
        search("/docs,payroll/_search"),
        403,
        "a `*` never spans a comma"
    );
    assert_eq!(
        search("/docs%2Cpayroll/_search"),
        403,
        "an encoded comma is a comma"
    );
    assert!(
        search("/docs%2A/_search") != 403,
        "an encoded wildcard is the wildcard"
    );
    assert_eq!(search("/%2A/_search"), 403);
    assert_eq!(search("/_all/_search"), 403);
    assert_eq!(
        search("/docs,-payroll/_search"),
        403,
        "an exclusion is refused"
    );
    assert_eq!(search("/docs,/_search"), 403, "an empty element is refused");
    assert_eq!(search("/payroll/_search"), 403);
    assert!(
        search("/docs%252Cpayroll/_search") != 200,
        "double encoding is a name, not a list"
    );
}

#[test]
fn an_index_list_longer_than_the_cap_is_refused() {
    let r = node_with(LOGS_RW);
    let many = vec!["docs"; 300].join(",");
    assert_eq!(
        send(&r, USER, "GET", &format!("/{many}/_search"), None).0,
        403
    );
    let few = ["docs"; 3].join(",");
    assert_ne!(
        send(&r, USER, "GET", &format!("/{few}/_search"), None).0,
        403
    );
}
