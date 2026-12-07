use super::*;

#[test]
fn roles_follow_the_build_switches() {
    let roles = enabled_roles();
    assert_eq!(roles.contains(&Role::Reader), cfg!(feature = "reader"));
    assert_eq!(roles.contains(&Role::Writer), cfg!(feature = "writer"));
    assert_eq!(
        roles.contains(&Role::Coordinator),
        cfg!(feature = "coordinator")
    );
}

#[test]
fn names_are_distinct() {
    let names = [Role::Reader, Role::Writer, Role::Coordinator].map(Role::name);
    assert_eq!(names, ["reader", "writer", "coordinator"]);
}
