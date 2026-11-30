//! References to models: who names a model, and the add and delete race.

use oss_blob::Emulator;

use super::*;

fn refs() -> ModelRefs {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 24, 3));
    ModelRefs::new(&store, "", 1 << 16)
}

// docs/specs/knn-plugin-api AC-24
#[test]
fn the_models_a_mapping_names_are_found_once_each() {
    let mapping = r#"{"properties":{
        "a":{"type":"knn_vector","model_id":"m1"},
        "b":{"type":"knn_vector","model_id":"m1"},
        "c":{"type":"knn_vector","model_id":"m2"},
        "d":{"type":"knn_vector","dimension":3},
        "e":{"type":"keyword"}}}"#;
    assert_eq!(model_ids(mapping), ["m1", "m2"]);
    assert!(model_ids("not json").is_empty());
}

// docs/specs/knn-plugin-api AC-24
#[test]
fn a_delete_sees_the_indices_that_named_the_model() {
    let refs = refs();
    refs.add("m1", "idx-a").unwrap();
    refs.add("m1", "idx-b").unwrap();
    refs.add("m2", "idx-c").unwrap();
    let mut names = refs.begin_delete("m1").unwrap();
    names.sort();
    assert_eq!(names, ["idx-a", "idx-b"]);
    refs.remove("m1", "idx-a");
    assert_eq!(refs.begin_delete("m1").unwrap(), ["idx-b"]);
}

// docs/specs/knn-plugin-api AC-24
#[test]
fn an_index_cannot_name_a_model_being_deleted_and_may_after_it_ends() {
    let refs = refs();
    refs.begin_delete("m1").unwrap();
    let err = refs.add("m1", "idx-a");
    assert!(err.is_err());
    assert!(
        refs.begin_delete("m1").unwrap().is_empty(),
        "the refused add left nothing"
    );
    refs.end_delete("m1");
    refs.add("m1", "idx-a").unwrap();
}
