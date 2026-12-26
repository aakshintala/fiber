use contract::ErrorCode;

use super::{startup_home_with, startup_with, startup_workspace_with};

#[test]
fn session_start_tightens_home_and_run_with_named_notices() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use crate::credential::Labels;
    use crate::parts::parts_in;
    use crate::session_extensions::RepositoryScope;

    let temp = fakes::TempDir::new("fiber-startup-private-modes");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let run = home.join("run");
    std::fs::create_dir(&run).unwrap();
    for directory in [&home, &run] {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let model = serde_json::json!({
        "name": "acme",
        "models": [{
            "id": "test",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000
        }]
    });
    crate::test_support::install_extension(
        &home,
        "extensions/acme-ext",
        serde_json::json!({
            "name": "acme-ext",
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": extensions::API,
        }),
        &[("acme", model)],
    );
    config::store_credential(
        &home,
        "acme",
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    std::fs::write(home.join("config.json"), r#"{"model":"acme/test"}"#).unwrap();
    let extensions = home.join("extensions");
    let protected = home.join("projects/existing/protected-paths");
    std::fs::create_dir_all(&protected).unwrap();
    for directory in [&extensions, &protected] {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o775)).unwrap();
    }

    let parts = parts_in(
        home.clone(),
        workspace,
        Vec::new(),
        None,
        Labels::default(),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    )
    .unwrap();

    assert_eq!(
        std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&run).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for directory in [&home, &run, &extensions, &protected] {
        assert_eq!(
            std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let notices: Vec<_> = parts
            .mcp
            .notices
            .iter()
            .filter(|notice| notice.code.name() == "permissions_tightened")
            .filter(|notice| {
                notice.message == format!("Permissions were tightened for {}.", directory.display())
            })
            .collect();
        assert_eq!(notices.len(), 1, "one notice names {}", directory.display());
    }
}

#[test]
fn home_failure_keeps_its_code_and_sentence() {
    let failure = startup_home_with(|| Err(config::ConfigError::FiberHome("FIBER_HOME is empty.")))
        .unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(failure.message, "FIBER_HOME is empty.");
}

#[test]
fn session_start_refuses_a_home_owned_by_another_user() {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;

    use crate::credential::Labels;
    use crate::parts::parts_in;
    use crate::session_extensions::RepositoryScope;

    let home = std::path::PathBuf::from("/");
    if std::fs::metadata(&home).unwrap().uid() == rustix::process::geteuid().as_raw() {
        return;
    }
    let temp = fakes::TempDir::new("fiber-startup-foreign-home");
    let failure = match parts_in(
        home,
        temp.path().to_path_buf(),
        Vec::new(),
        None,
        Labels::default(),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    ) {
        Err(failure) => failure,
        Ok(_) => panic!("a session must refuse a home owned by another user"),
    };

    assert_eq!(failure.code, ErrorCode::IoFailed);
    assert!(failure.message.contains("/"), "{}", failure.message);
}

#[test]
fn workspace_failure_names_the_current_directory() {
    let failure = startup_workspace_with(|| Err(std::io::Error::other("gone"))).unwrap_err();
    assert_eq!(failure.code, ErrorCode::IoFailed);
    assert_eq!(failure.message, "the current directory: gone");
}

#[test]
fn home_failure_wins_and_the_workspace_is_not_read() {
    let failure = startup_with(
        || Err(config::ConfigError::FiberHome("FIBER_HOME is empty.")),
        || panic!("a home failure leaves the workspace unread"),
    )
    .unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(failure.message, "FIBER_HOME is empty.");
}
