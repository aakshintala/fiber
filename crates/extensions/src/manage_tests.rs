//! The superseded-copy cleanup: staging a replacement removes the previous
//! copy first, and a failure there keeps the item for `Plan::drop`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::{ArchiveMember, ArchiveUpdate, Item, empty, plan_extension_update, retire};
use crate::git::Origin;
use crate::install::{Provenance, Record};

/// A file mode restored on drop, so a failure still leaves the tree
/// removable.
struct RestoreMode {
    path: PathBuf,
    mode: u32,
}

impl RestoreMode {
    fn set(path: &std::path::Path, mode: u32) -> Self {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        Self {
            path: path.to_owned(),
            mode: 0o755,
        }
    }
}

impl Drop for RestoreMode {
    fn drop(&mut self) {
        fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode)).unwrap_or(());
    }
}

#[test]
fn retiring_an_absent_name_changes_nothing() {
    let held = fakes::TempDir::new("fiber-retire-absent");
    let clock = fakes::clock::FakeClock::new();
    let mut plan = empty(&held.path().join("home"), &*clock).unwrap();
    retire(&mut plan, "example.com/acme/missing").unwrap();
    assert!(plan.items.is_empty());
}

/// `unlock` releases the lock over `extensions/`: while the plan holds
/// it a second lock attempt fails at once, and after `unlock` it
/// succeeds. `StagedUpdate::commit` releases the lock here, before the
/// docs swap, so the swap and any later operation take it freely.
#[test]
fn unlock_releases_the_extensions_lock() {
    let held = fakes::TempDir::new("fiber-unlock");
    let clock = fakes::clock::FakeClock::new();
    let home = held.path().join("home");
    let mut plan = empty(&home, &*clock).unwrap();
    let lock_path = config::extensions_dir(&home).join(".lock");
    let probe = || {
        std::fs::File::options()
            .read(true)
            .open(&lock_path)
            .unwrap()
            .try_lock()
    };
    // The plan holds the lock, so the release below is what frees it,
    // not the plan's later drop.
    assert!(
        matches!(probe(), Err(std::fs::TryLockError::WouldBlock)),
        "the plan holds the lock"
    );
    plan.unlock();
    assert!(probe().is_ok(), "unlock releases the lock");
}

#[test]
fn fetch_scratch_directory_is_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let held = fakes::TempDir::new("fiber-private-fetch-scratch");
    let clock = fakes::clock::FakeClock::new();
    let plan = empty(&held.path().join("home"), &*clock).unwrap();
    let mode = std::fs::metadata(plan.scratch.path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "fetch scratch directory mode");
}

#[test]
fn fetch_scratch_lies_in_fiber_home_outside_system_temp() {
    // A home under `$HOME`, as the sandbox tests place theirs, so the
    // system temp directory is not an ancestor of it.
    let user_home = std::env::var("HOME").unwrap();
    let held = fakes::TempDir::under(std::path::Path::new(&user_home), "fiber-fetch-outside");
    let home = held.path().join("home");
    let clock = fakes::clock::FakeClock::new();
    let plan = empty(&home, &*clock).unwrap();
    let scratch = plan.scratch.path();
    assert_eq!(
        scratch.parent(),
        Some(config::fetch_scratch_dir(&home).as_path()),
        "the scratch's parent"
    );
    let canonical = fs::canonicalize(scratch).unwrap();
    assert!(
        canonical.starts_with(fs::canonicalize(&home).unwrap()),
        "{canonical:?} lies in Fiber home"
    );
    assert!(
        !canonical.starts_with(fs::canonicalize(std::env::temp_dir()).unwrap()),
        "{canonical:?} lies outside the system temp directory"
    );
}

#[test]
fn fetch_scratch_refused_in_home_fails_the_plan() {
    let held = fakes::TempDir::new("fiber-fetch-refused");
    let home = held.path().join("home");
    let fetch = config::fetch_scratch_dir(&home);
    fs::create_dir_all(fetch.parent().unwrap()).unwrap();
    fs::write(&fetch, "in the way").unwrap();
    let clock = fakes::clock::FakeClock::new();
    let Err(err) = empty(&home, &*clock) else {
        panic!("a scratch that cannot be made in home fails the plan");
    };
    let crate::Error::Io { path, .. } = &err else {
        panic!("expected Error::Io, got {err:?}");
    };
    assert_eq!(path, &fetch);
    assert!(
        !home.join("extensions").exists(),
        "the scratch comes first, so the lock's directory is never made"
    );
}

#[test]
fn a_superseded_copy_that_cannot_be_removed_keeps_its_item() {
    let held = fakes::TempDir::new("fiber-retire");
    let clock = fakes::clock::FakeClock::new();
    let home = held.path().join("home");
    let mut plan = empty(&home, &*clock).unwrap();
    // A real staged extension, so the item holds a manifest and providers.
    let source = held.path().join("src");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("extension.json"),
        r#"{"name":"acme","version":"v1","fiber":"0.1.0","api":1}"#,
    )
    .unwrap();
    let record = Record {
        name: "acme".into(),
        provenance: Provenance::Path(source.clone()),
        version: "v1".into(),
        requested: true,
        floor: None,
    };
    let (manifest, providers, paths) =
        crate::install::stage(&home, &source, "0.1.0", &record).unwrap();
    let name = manifest.name.clone();
    let fresh = paths.fresh.clone();
    plan.items.insert(
        name.clone(),
        Item {
            name: name.clone(),
            version: "v1".into(),
            provenance: record.provenance.clone(),
            changes: None,
            manifest,
            providers,
            paths,
            retained: None,
        },
    );
    // A subdirectory holding files, made unwriteable, so removing the
    // staged copy fails with `PermissionDenied`.
    let sub = fresh.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("v"), "x").unwrap();
    fs::write(sub.join("probe"), "x").unwrap();
    let restore = RestoreMode::set(&sub, 0o500);
    // Precondition: without write permission the probe cannot go, so a
    // root runner fails here loudly instead of passing vacuously.
    let probe_err = fs::remove_file(sub.join("probe")).unwrap_err();
    assert_eq!(
        probe_err.kind(),
        std::io::ErrorKind::PermissionDenied,
        "{probe_err}"
    );
    let err = retire(&mut plan, &name).unwrap_err();
    assert!(matches!(&err, crate::Error::Io { .. }), "{err}");
    assert!(
        err.to_string().contains(&fresh.display().to_string()),
        "{err}"
    );
    // The previous item stays in the plan, so `Plan::drop` still owns it.
    assert_eq!(
        plan.items.get(&name).map(|item| item.paths.fresh.clone()),
        Some(fresh.clone())
    );
    drop(restore);
    drop(plan);
    assert!(!fresh.exists());
}

/// A moved dependency can first be superseded by another batch candidate.
/// Resolution must use the retained manifest, not either fetched manifest;
/// its record-only change also rolls back if another member fails.
#[test]
fn batch_retains_moved_dependencies_without_the_old_git_object_and_rolls_back_records() {
    fakes::within(
        "batch moved dependency",
        fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            use fakes::git::git;
            for (superseded, fail) in [(false, false), (true, false), (false, true)] {
                let fixture = ArchiveFixture::new();
                let dep = "example.com/acme/a-dep";
                let leaf = "example.com/acme/leaf";
                let sibling = "example.com/acme/sibling";
                let root_name = "z-root";
                let dep_repo = fakes::git::repo("batch-dep");
                let leaf_repo = fakes::git::repo("batch-leaf");
                let sibling_repo = fakes::git::repo("batch-sibling");
                let publish = |dir: &std::path::Path,
                               name: &str,
                               tag: &str,
                               depends: Value,
                               step: &str| {
                    fs::write(dir.join("extension.json"), json!({"name":name,"version":"1.0.0","fiber":"0.0.0","api":1,"depends":depends,"install":["sh","-c",step]}).to_string()).unwrap();
                    git(dir, &["add", "."]);
                    git(dir, &["commit", "--allow-empty", "-qm", "release"]);
                    git(dir, &["tag", tag]);
                };
                publish(leaf_repo.path(), leaf, "v1.0.0", json!({}), "true");
                publish(
                    dep_repo.path(),
                    dep,
                    "v1.0.0",
                    dependencies(&[(leaf, "1.0")]),
                    "echo original >> counter",
                );
                publish(sibling_repo.path(), sibling, "v1.0.0", json!({}), "true");
                let original = git(dep_repo.path(), &["rev-parse", "HEAD"]);
                let paths = [
                    (dep, dep_repo.path().to_path_buf()),
                    (leaf, leaf_repo.path().to_path_buf()),
                    (sibling, sibling_repo.path().to_path_buf()),
                ];
                let origin = Origin::new("git", move |repo| {
                    let path = paths.iter().find(|(name, _)| *name == repo).unwrap();
                    format!("file://{}", path.1.display())
                });
                let clock = fakes::clock::SystemClock;
                for name in [dep, sibling] {
                    super::plan(
                        &fixture.home,
                        &super::Request::Install(name.into()),
                        "1.0.0",
                        &origin,
                        &clock,
                    )
                    .unwrap()
                    .commit()
                    .unwrap();
                }
                let dep_files = fixture.home.join("extensions").join(config::dir_name(dep));
                let record_file = dep_files.join(".fiber.json");
                let mut record: Value =
                    serde_json::from_slice(&fs::read(&record_file).unwrap()).unwrap();
                record["requested"] = json!(false);
                fs::write(&record_file, record.to_string()).unwrap();
                let before = fs::read(&record_file).unwrap();
                let root_source = fixture.install_path(root_name, root_name, "1.0.0");
                // The new path root starts requiring the old major only after
                // the batch has selected each installed git member.
                fs::write(root_source.join("extension.json"), json!({"name":root_name,"version":"1.0.0","fiber":"0.0.0","api":1,"depends":dependencies(&[(dep,"1.0")]),"install":["sh","-c",if fail { "exit 17" } else { "true" }]}).to_string()).unwrap();
                let branch = git(dep_repo.path(), &["symbolic-ref", "--short", "HEAD"]);
                git(dep_repo.path(), &["checkout", "--orphan", "replacement"]);
                git(dep_repo.path(), &["rm", "-rf", "."]);
                git(dep_repo.path(), &["tag", "-d", "v1.0.0"]);
                publish(
                    dep_repo.path(),
                    dep,
                    "v1.0.0",
                    dependencies(&[("example.com/acme/unavailable", "1.0")]),
                    "exit 99",
                );
                let candidate = git(dep_repo.path(), &["rev-parse", "HEAD"]);
                if superseded {
                    git(dep_repo.path(), &["tag", "v2.0.0"]);
                }
                git(dep_repo.path(), &["branch", "-D", &branch]);
                git(
                    dep_repo.path(),
                    &["reflog", "expire", "--expire=now", "--all"],
                );
                git(dep_repo.path(), &["gc", "--prune=now"]);
                // The original object is genuinely absent, not merely untagged.
                let remaining = git(dep_repo.path(), &["rev-list", "--all"]);
                assert!(!remaining.contains(&original));
                publish(sibling_repo.path(), sibling, "v1.1.0", json!({}), "true");
                let plan = super::plan_updates(
                    &fixture.home,
                    "1.0.0",
                    &origin,
                    &clock,
                    &std::collections::BTreeSet::new(),
                    |_, _| Ok(()),
                )
                .unwrap();
                let notices: Vec<_> = plan.moved_tags().collect();
                assert_eq!(notices.len(), 1);
                assert_eq!(notices[0].name, dep);
                assert_eq!(notices[0].installed, original);
                assert_eq!(notices[0].candidate, candidate);
                let retained = plan.items().find(|item| item.name == dep).unwrap();
                assert!(retained.is_retained());
                assert_eq!(
                    retained.manifest.depends,
                    std::collections::BTreeMap::from([(leaf.into(), "1.0".into())])
                );
                let result = plan.commit();
                if fail {
                    assert!(result.is_err());
                    assert_eq!(fs::read(&record_file).unwrap(), before);
                } else {
                    let names = result.unwrap();
                    assert!(!names.contains(&dep.to_string()));
                    let after = crate::list(&fixture.home, &clock).unwrap();
                    let retained = after
                        .installed
                        .iter()
                        .find(|item| item.name == dep)
                        .unwrap();
                    assert!(!retained.requested);
                    assert_eq!(retained.provenance, Provenance::Git { commit: original });
                    assert_eq!(
                        retained.floor.as_deref(),
                        if superseded { None } else { Some("v1.0.0") }
                    );
                    assert_eq!(
                        after
                            .installed
                            .iter()
                            .find(|item| item.name == sibling)
                            .unwrap()
                            .version,
                        "v1.1.0"
                    );
                }
                assert_eq!(
                    fs::read_to_string(dep_files.join("counter")).unwrap(),
                    "original\n"
                );
            }
        },
    );
}

const MUSE: &str = "github.com/aakshintala/fiber/providers/muse";
const NEEDS_MUSE: &str = "github.com/aakshintala/fiber/providers/needs-muse";
const UNRELATED: &str = "github.com/acme/unrelated";
const RELEASE_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

struct ArchiveFixture {
    root: fakes::TempDir,
    home: PathBuf,
}

impl ArchiveFixture {
    fn new() -> Self {
        let root = fakes::TempDir::new("fiber-archive-update-manager");
        let home = root.path().join("home");
        Self { root, home }
    }

    fn install(
        &self,
        short: &str,
        name: &str,
        version: &str,
        requested: bool,
        floor: Option<&str>,
        depends: Value,
    ) {
        let dir = self.home.join("extensions").join(short);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("extension.json"),
            json!({
                "name": name,
                "version": version,
                "fiber": "0.0.0",
                "api": 1,
                "depends": depends,
            })
            .to_string(),
        )
        .unwrap();
        let mut record = json!({
            "name": name,
            "version": version,
            "requested": requested,
            "source": { "commit": RELEASE_COMMIT },
        });
        if let Some(floor) = floor {
            record["floor"] = json!(floor);
        }
        fs::write(dir.join(".fiber.json"), record.to_string()).unwrap();
    }

    fn install_path(&self, short: &str, name: &str, version: &str) -> PathBuf {
        let source = self.root.path().join("sources").join(short);
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("extension.json"),
            json!({
                "name": name,
                "version": version,
                "fiber": "0.0.0",
                "api": 1,
                "depends": {},
            })
            .to_string(),
        )
        .unwrap();
        let dir = self.home.join("extensions").join(short);
        fs::create_dir_all(&dir).unwrap();
        fs::copy(source.join("extension.json"), dir.join("extension.json")).unwrap();
        fs::write(
            dir.join(".fiber.json"),
            json!({
                "name": name,
                "version": version,
                "requested": true,
                "source": { "path": source },
            })
            .to_string(),
        )
        .unwrap();
        source
    }

    fn member(
        &self,
        short: &str,
        name: &str,
        version: &str,
        depends: Value,
        contents: &str,
    ) -> ArchiveMember {
        let source = self.root.path().join("archive").join(short);
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("extension.json"),
            json!({
                "name": name,
                "version": version,
                "fiber": "0.0.0",
                "api": 1,
                "depends": depends,
            })
            .to_string(),
        )
        .unwrap();
        fs::write(source.join("NOTES.md"), contents).unwrap();
        ArchiveMember {
            short: short.to_owned(),
            name: name.to_owned(),
            source,
        }
    }

    fn record(&self, short: &str) -> Value {
        serde_json::from_slice(
            &fs::read(self.home.join("extensions").join(short).join(".fiber.json")).unwrap(),
        )
        .unwrap()
    }

    fn origin(&self) -> Origin {
        Origin::new("fiber-no-such-git-program", |repo| repo.to_owned())
    }
}

fn dependencies(entries: &[(&str, &str)]) -> Value {
    Value::Object(
        entries
            .iter()
            .map(|(name, minimum)| ((*name).to_owned(), json!(minimum)))
            .collect(),
    )
}

#[test]
fn archive_extension_update_named_stages_only_its_root_and_required_dependency() {
    let fixture = ArchiveFixture::new();
    fixture.install("muse", MUSE, "v1.2.0", false, Some("v1.0.0"), json!({}));
    fixture.install(
        "needs-muse",
        NEEDS_MUSE,
        "v1.0.0",
        true,
        Some("v0.8.0"),
        dependencies(&[(MUSE, "1.2")]),
    );
    fixture.install("unrelated", UNRELATED, "v0.9.0", true, None, json!({}));
    let members = [
        fixture.member("muse", MUSE, "1.5.0", json!({}), "new muse"),
        fixture.member(
            "needs-muse",
            NEEDS_MUSE,
            "1.1.0",
            dependencies(&[(MUSE, "1.5")]),
            "new dependent",
        ),
        fixture.member(
            "unrelated",
            UNRELATED,
            "1.0.0",
            json!({}),
            "unrelated archive",
        ),
    ];
    let clock = fakes::clock::FakeClock::new();
    let plan = plan_extension_update(
        &fixture.home,
        "1.5.0",
        &fixture.origin(),
        clock.as_ref(),
        ArchiveUpdate {
            members: &members,
            release_version: "1.5.0",
            release_commit: RELEASE_COMMIT,
            name: Some(NEEDS_MUSE),
        },
    )
    .unwrap();
    let mut staged: Vec<_> = plan.items().map(|item| item.name.as_str()).collect();
    staged.sort();
    assert_eq!(staged, [MUSE, NEEDS_MUSE]);
    assert!(
        plan.fresh_names().next().is_none(),
        "both the named root and its required dependency are already installed"
    );
    let committed = plan.commit().unwrap();
    assert_eq!(committed.len(), 2);

    let root = fixture.record("needs-muse");
    assert_eq!(root["version"], "1.5.0");
    assert_eq!(root["requested"], true);
    assert_eq!(root.get("floor"), None);
    let dependency = fixture.record("muse");
    assert_eq!(dependency["version"], "1.5.0");
    assert_eq!(dependency["requested"], false);
    assert_eq!(dependency["floor"], "v1.0.0");
    assert_eq!(fixture.record("unrelated")["version"], "v0.9.0");
}

#[test]
fn archive_extension_update_named_keeps_a_path_dependency_on_its_recorded_path() {
    let fixture = ArchiveFixture::new();
    fixture.install(
        "needs-muse",
        NEEDS_MUSE,
        "1.0.0",
        true,
        None,
        dependencies(&[(MUSE, "1.5")]),
    );
    let source = fixture.install_path("muse", MUSE, "1.4.0");
    fs::write(
        source.join("extension.json"),
        json!({
            "name": MUSE,
            "version": "1.5.0",
            "fiber": "0.0.0",
            "api": 1,
            "depends": {},
        })
        .to_string(),
    )
    .unwrap();
    let members = [
        fixture.member(
            "needs-muse",
            NEEDS_MUSE,
            "1.1.0",
            dependencies(&[(MUSE, "1.5")]),
            "archive root",
        ),
        fixture.member("muse", MUSE, "1.5.0", json!({}), "archive dependency"),
    ];
    let clock = fakes::clock::FakeClock::new();
    let plan = plan_extension_update(
        &fixture.home,
        "1.5.0",
        &fixture.origin(),
        clock.as_ref(),
        ArchiveUpdate {
            members: &members,
            release_version: "1.5.0",
            release_commit: RELEASE_COMMIT,
            name: Some(NEEDS_MUSE),
        },
    )
    .unwrap();

    assert_eq!(
        plan.items().find(|item| item.name == MUSE).unwrap().version,
        "1.5.0"
    );
    plan.commit().unwrap();
    let record = fixture.record("muse");
    assert_eq!(record["version"], "1.5.0");
    let canonical_source = fs::canonicalize(&source).unwrap();
    assert_eq!(
        record["source"]["path"],
        canonical_source.to_string_lossy().as_ref()
    );
}

#[test]
fn archive_extension_update_all_keeps_first_party_path_members_on_their_recorded_path() {
    let fixture = ArchiveFixture::new();
    let name = "github.com/aakshintala/fiber/extensions/memory";
    let source = fixture.install_path("memory", name, "1.4.0");
    let members = [fixture.member("memory", name, "1.5.0", json!({}), "archive")];
    let clock = fakes::clock::FakeClock::new();
    let plan = plan_extension_update(
        &fixture.home,
        "1.5.0",
        &fixture.origin(),
        clock.as_ref(),
        ArchiveUpdate {
            members: &members,
            release_version: "1.5.0",
            release_commit: RELEASE_COMMIT,
            name: None,
        },
    )
    .unwrap();

    assert_eq!(plan.items().next().unwrap().version, "1.4.0");
    plan.commit().unwrap();
    let record = fixture.record("memory");
    assert_eq!(record["version"], "1.4.0");
    let canonical_source = fs::canonicalize(&source).unwrap();
    assert_eq!(
        record["source"]["path"],
        canonical_source.to_string_lossy().as_ref()
    );
}

#[test]
fn archive_extension_update_all_records_new_floors_for_unrequested_members() {
    let fixture = ArchiveFixture::new();
    fixture.install("muse", MUSE, "v1.2.0", false, Some("v1.0.0"), json!({}));
    fixture.install(
        "needs-muse",
        NEEDS_MUSE,
        "v1.0.0",
        true,
        None,
        dependencies(&[(MUSE, "1.2")]),
    );
    let members = [
        fixture.member("muse", MUSE, "1.5.0", json!({}), "new muse"),
        fixture.member(
            "needs-muse",
            NEEDS_MUSE,
            "1.5.0",
            dependencies(&[(MUSE, "1.5")]),
            "new dependent",
        ),
    ];
    let clock = fakes::clock::FakeClock::new();
    let plan = plan_extension_update(
        &fixture.home,
        "1.5.0",
        &fixture.origin(),
        clock.as_ref(),
        ArchiveUpdate {
            members: &members,
            release_version: "1.5.0",
            release_commit: RELEASE_COMMIT,
            name: None,
        },
    )
    .unwrap();
    let mut staged: Vec<_> = plan.items().map(|item| item.name.as_str()).collect();
    staged.sort();
    assert_eq!(staged, [MUSE, NEEDS_MUSE]);
    plan.commit().unwrap();

    let dependency = fixture.record("muse");
    assert_eq!(dependency["version"], "1.5.0");
    assert_eq!(dependency["requested"], false);
    assert_eq!(dependency["floor"], "v1.5.0");
    let requested = fixture.record("needs-muse");
    assert_eq!(requested["requested"], true);
    assert_eq!(requested["floor"], "v1.5.0");
}

/// Updates the archive members of `fixture` to `release`, committing, and
/// returns the names staged.
fn update_from_archive(
    fixture: &ArchiveFixture,
    release: &str,
    members: &[ArchiveMember],
    name: Option<&str>,
) -> Vec<String> {
    let clock = fakes::clock::FakeClock::new();
    let plan = plan_extension_update(
        &fixture.home,
        release,
        &fixture.origin(),
        clock.as_ref(),
        ArchiveUpdate {
            members,
            release_version: release,
            release_commit: RELEASE_COMMIT,
            name,
        },
    )
    .unwrap();
    plan.commit().unwrap()
}

#[test]
fn archive_extension_update_all_to_a_candidate_keeps_the_floor_it_had() {
    let fixture = ArchiveFixture::new();
    fixture.install("muse", MUSE, "v1.1.0", false, Some("v1.0.0"), json!({}));
    fixture.install(
        "needs-muse",
        NEEDS_MUSE,
        "v1.1.0",
        true,
        None,
        dependencies(&[(MUSE, "1.0")]),
    );
    let members = [
        fixture.member("muse", MUSE, "1.2.0-rc.1", json!({}), "new muse"),
        fixture.member(
            "needs-muse",
            NEEDS_MUSE,
            "1.2.0-rc.1",
            dependencies(&[(MUSE, "1.0")]),
            "new dependent",
        ),
    ];
    assert_eq!(
        update_from_archive(&fixture, "1.2.0-rc.1", &members, None).len(),
        2
    );
    assert_eq!(fixture.record("muse")["version"], "1.2.0-rc.1");
    assert_eq!(fixture.record("muse")["floor"], "v1.0.0");
    assert_eq!(fixture.record("needs-muse").get("floor"), None);
}

#[test]
fn an_archive_update_never_moves_an_installed_candidate_to_an_older_release() {
    let fixture = ArchiveFixture::new();
    fixture.install("muse", MUSE, "1.2.0-rc.1", true, None, json!({}));
    let members = [fixture.member("muse", MUSE, "1.1.0", json!({}), "old muse")];
    for name in [Some(MUSE), None] {
        assert!(update_from_archive(&fixture, "1.1.0", &members, name).is_empty());
        assert_eq!(fixture.record("muse")["version"], "1.2.0-rc.1", "{name:?}");
    }
    let members = [fixture.member("muse", MUSE, "1.2.0", json!({}), "new muse")];
    assert_eq!(
        update_from_archive(&fixture, "1.2.0", &members, None),
        [MUSE]
    );
    assert_eq!(fixture.record("muse")["version"], "1.2.0");
}
