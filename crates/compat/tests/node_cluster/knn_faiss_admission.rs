//! Explicitly record the stock200/Rust400 gap without dependent-search passes.

use super::*;

#[test]
fn the_stock_accepted_faiss_create_is_refused_without_running_dependent_searches() {
    let mut fixtures: Vec<Fixture> = load_dir(&root().join("compat/knn-options"))
        .expect("fixtures")
        .into_iter()
        .filter(|(_, f)| f.name == "knn search over a faiss hnsw index")
        .map(|(_, f)| f)
        .collect();
    assert_eq!(fixtures.len(), 1);
    let mut fixture = fixtures.remove(0);
    assert_eq!(fixture.steps.len(), 29, "the unchanged stock recording");
    // Admin observations beyond the original first24 have their own fixtures.
    fixture.steps.truncate(24);
    let create = &fixture.steps[0];
    assert_eq!(create.name, "create");
    assert_eq!(create.response.as_ref().unwrap().status, 200);
    with_assembled(true, false, false, false, |mut target| {
        // Bypass Shell's historical request adaptation: retain index.knn and
        // every recorded mapping value. Do not normalize the real difference.
        let refused = target.send(&create.request).unwrap();
        assert_eq!(refused.status, 400, "{refused:?}");
        let body = refused.body.unwrap();
        assert_eq!(body["error"]["type"], "mapper_parsing_exception");
        assert!(body.to_string().contains("native Faiss graph storage"));
        let mut exists = create.request.clone();
        exists.method = oss_compat::Method::Head;
        exists.body = oss_compat::Body::None;
        assert_eq!(target.send(&exists).unwrap().status, 404);
    });
    assert_eq!(fixture.steps.len().saturating_sub(1), 23);
    eprintln!(
        "Faiss fixture: stock200/Rust400 create difference; 23dependent ingest/search observations NOT-RUN"
    );
}
