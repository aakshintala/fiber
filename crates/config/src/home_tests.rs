use std::path::Path;

use crate::{ProjectKey, home::one_file_name};

#[test]
fn for_project_uses_the_support_key() {
    let long = format!("/{}", "x".repeat(260));
    for project in [Path::new("/"), Path::new("single"), Path::new(&long)] {
        let key = ProjectKey::for_project(project);
        assert!(one_file_name(key.as_str()));
        assert_eq!(key.as_str(), support::project_key::project_key(project));
    }
}
