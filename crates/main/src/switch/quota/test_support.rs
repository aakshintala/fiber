use super::super::*;
use crate::switch::tests::{assembled, install_extension};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct Fixture {
    pub(super) _root: fakes::TempDir,
    pub(super) switching: Arc<Switching>,
    pub(super) counter: PathBuf,
    pub(super) marker: PathBuf,
}

fn install(home: &Path, root: &Path, name: &str, quota: bool, counter: &Path) {
    let src = root.join(name);
    install_extension(
        root,
        name,
        json!({"name":name, "version":"v0.0.0", "fiber":"0.0.0", "api":1}),
        &[(
            name,
            json!({"name":name,"models":[{"id":"m", "protocol":"openai-responses", "base_url":"http://127.0.0.1:9/v1", "context_window":1000}]}),
        )],
    );
    std::fs::create_dir_all(src.join("providers")).unwrap();
    let function = if quota {
        "quota = { timeout = 1000, run = function() return { windows = { {name = 'weekly', used_percent = 35} } } end }"
    } else {
        ""
    };
    std::fs::write(src.join(format!("providers/{name}.lua")), format!("local ok, seen = pcall(host.fs.read, '{counter}')\nif not ok or seen == nil then seen = '' end\nhost.fs.write('{counter}', seen .. 'x')\nfiber.provider('{name}', {{ {function} }})", counter=counter.display())).unwrap();
    extensions::plan(
        home,
        &extensions::Request::Path(src),
        "0.1.0",
        &extensions::Origin::github(),
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap()
    .commit()
    .unwrap();
}

pub(super) fn fixture(extra: bool, all_failed: bool, overrides: &[&str]) -> Fixture {
    let root = fakes::TempDir::new("fiber-quota-store");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    ::support::private_fs::create_private_dir(&home).unwrap();
    let counter = root.path().join("qp-runs");
    let marker = root.path().join("nq-read");
    install(&home, root.path(), "qp", true, &counter);
    std::fs::create_dir_all(home.join("credentials/qp")).unwrap();
    for label in ["work", "home", "broken"] {
        std::fs::write(
            home.join(format!("credentials/qp/{label}")),
            if all_failed || label == "broken" {
                ""
            } else {
                "key"
            },
        )
        .unwrap();
    }
    let mut options: Vec<String> = overrides.iter().map(|s| (*s).into()).collect();
    if extra {
        install(
            &home,
            root.path(),
            "empty",
            true,
            &root.path().join("empty-runs"),
        );
        install(
            &home,
            root.path(),
            "nq",
            false,
            &root.path().join("nq-runs"),
        );
        install(&home, root.path(), "zq", true, &root.path().join("zq-runs"));
        options.push(format!(
            "providers.nq.credentials.work.command={}",
            json!([
                "sh",
                "-c",
                format!("echo ran > '{}'; echo key", marker.display())
            ])
        ));
        std::fs::create_dir_all(home.join("credentials/zq")).unwrap();
        std::fs::write(home.join("credentials/zq/work"), "key").unwrap();
    }
    let config = crate::test_support::load(
        &home,
        &workspace,
        "test",
        options.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let switching = assembled(&home, config, BTreeMap::new(), &[]);
    Fixture {
        _root: root,
        switching,
        counter,
        marker,
    }
}
