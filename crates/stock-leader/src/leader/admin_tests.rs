use super::*;

fn index(name: &str, uuid: &str) -> Index {
    Index {
        name: name.to_owned(),
        uuid: uuid.to_owned(),
    }
}

#[test]
fn a_delete_names_its_indices_as_java_prints_them() {
    let op = AdminOp::delete(vec![index("a", "u"), index("b", "_na_")], 7);
    assert_eq!(op.source(), "delete-index [[a/u], [b]]");
    assert_eq!(
        op,
        AdminOp::Delete {
            indices: vec![index("a", "u"), index("b", "_na_")],
            wall_ms: 7,
            max_tombstones: MAX_TOMBSTONES,
        }
    );
    assert_eq!(index_list(&[]), "[]");
}
