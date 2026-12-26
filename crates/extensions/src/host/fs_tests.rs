//! `host.fs` and `host.data_dir` (`docs/extensions.md`, "Host calls").

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use config::{Config, ProjectKey, Sources};
use contract::files::PathLock;
use fakes::{Deadline, FakeLock};
use mlua::{Lua, LuaString, Table, Value as LuaValue};
use serde_json::Value;

use super::{Ctx, Fs, install};

/// How long a test waits for a lock or a thread before failing.
const DEADLINE: Duration = Duration::from_secs(10);

struct Setup {
    root: fakes::TempDir,
    locks: Arc<FakeLock>,
}

impl Setup {
    fn new() -> Self {
        let root = fakes::TempDir::new("fiber-host-fs");
        ::support::private_fs::create_private_dir(&root.path().join("home")).unwrap();
        fs::create_dir(root.path().join("workspace")).unwrap();
        Self {
            root,
            locks: Arc::new(FakeLock::new()),
        }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn workspace(&self) -> PathBuf {
        self.root.path().join("workspace")
    }

    fn locks(&self) -> Arc<dyn PathLock> {
        Arc::clone(&self.locks) as Arc<dyn PathLock>
    }

    fn fs(&self) -> Fs {
        Fs {
            workspace: self.workspace(),
            locks: Some(self.locks()),
            machine_dir: Some(self.home().join("data").join("fiber.test-notes")),
            project_dir: Some(
                self.home()
                    .join("projects")
                    .join("p")
                    .join("data")
                    .join("fiber.test-notes"),
            ),
            memory_cap: crate::MEMORY_CAP,
        }
    }

    fn session(&self) -> super::super::Session {
        let config = Config::load(Sources {
            home: self.home(),
            workspace: self.workspace(),
            project: ProjectKey::new("p").unwrap(),
            overrides: Vec::new(),
        })
        .unwrap();
        super::super::Session {
            config,
            repo_settings: Vec::new(),
            locks: self.locks(),
        }
    }

    /// Lua with `host.fs` and `host.data_dir` for `fiber.test/notes` in
    /// project `p`, locking through the shared fake.
    fn lua(&self) -> Lua {
        self.lua_for("fiber.test/notes")
    }

    /// [`Setup::lua`] for the extension named `extension`.
    fn lua_for(&self, extension: &str) -> Lua {
        let session = self.session();
        let lua = Lua::new();
        let host = lua.create_table().unwrap();
        let failure = crate::host::failure::install(&lua).unwrap().failure;
        install(
            &lua,
            &host,
            Ctx {
                workspace: self.workspace(),
                home: self.home(),
                extension,
                memory_cap: crate::MEMORY_CAP,
                session: Some(&session),
            },
            &failure,
        )
        .unwrap();
        lua.globals().set("host", host).unwrap();
        lua
    }

    /// Lua with no session: relative paths resolve against the process's
    /// current directory, `lock = true` takes no lock, and `host.data_dir`
    /// raises.
    fn lua_without_session(&self) -> Lua {
        let lua = Lua::new();
        let host = lua.create_table().unwrap();
        let failure = crate::host::failure::install(&lua).unwrap().failure;
        install(
            &lua,
            &host,
            Ctx {
                workspace: std::env::current_dir().unwrap(),
                home: self.home(),
                extension: "fiber.test/notes",
                memory_cap: crate::MEMORY_CAP,
                session: None,
            },
            &failure,
        )
        .unwrap();
        lua.globals().set("host", host).unwrap();
        lua
    }
}

#[track_caller]
fn eval(lua: &Lua, code: &str) -> Value {
    crate::host::to_json(&lua.load(code).eval::<LuaValue>().unwrap()).unwrap()
}

#[track_caller]
fn fails(lua: &Lua, code: &str) -> String {
    lua.load(code).eval::<LuaValue>().unwrap_err().to_string()
}

#[test]
fn a_write_reads_back_what_it_wrote_as_bytes() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.mkdir(\"notes\")").exec().unwrap();
    lua.load("host.fs.write(\"notes/a.md\", \"hi\")")
        .exec()
        .unwrap();
    assert!(setup.workspace().join("notes/a.md").exists());
    assert_eq!(eval(&lua, "return host.fs.read(\"notes/a.md\")"), "hi");
    // Raw bytes, never required to be UTF-8.
    lua.load("host.fs.write(\"notes/raw.bin\", string.char(255, 254, 0))")
        .exec()
        .unwrap();
    let back: LuaString = lua
        .load("return host.fs.read(\"notes/raw.bin\")")
        .eval()
        .unwrap();
    assert_eq!(back.as_bytes(), [255, 254, 0]);
}

#[test]
fn a_relative_path_resolves_against_the_workspace() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.write(\"rel.md\", \"here\")")
        .exec()
        .unwrap();
    assert_eq!(fs::read(setup.workspace().join("rel.md")).unwrap(), b"here");
    fs::write(setup.workspace().join("abs-src.md"), "found").unwrap();
    let absolute = setup.workspace().join("abs-src.md");
    lua.globals()
        .set("abs", absolute.to_str().unwrap())
        .unwrap();
    assert_eq!(eval(&lua, "return host.fs.read(abs)"), "found");
}

#[test]
fn stat_reports_each_kind_and_nil_for_a_missing_path() {
    let setup = Setup::new();
    let lua = setup.lua();
    assert_eq!(eval(&lua, "return host.fs.stat(\"nope\")"), Value::Null);
    lua.load("host.fs.write(\"f.md\", \"hello\")")
        .exec()
        .unwrap();
    let file = eval(&lua, "return host.fs.stat(\"f.md\")");
    assert_eq!(file.get("kind"), Some(&Value::from("file")));
    assert_eq!(file.get("size"), Some(&Value::from(5)));
    assert!(file.get("modified_ms").is_some_and(|ms| ms.is_number()));
    fs::create_dir(setup.workspace().join("sub")).unwrap();
    assert_eq!(eval(&lua, "return host.fs.stat(\"sub\").kind"), "dir");
    symlink("f.md", setup.workspace().join("link")).unwrap();
    assert_eq!(eval(&lua, "return host.fs.stat(\"link\").kind"), "symlink");
}

#[test]
fn list_returns_sorted_names_without_dot_entries() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.mkdir(\"box\")").exec().unwrap();
    for name in ["c.md", "B.md", "a.md"] {
        fs::write(setup.workspace().join("box").join(name), "x").unwrap();
    }
    fs::create_dir(setup.workspace().join("box").join("sub")).unwrap();
    assert_eq!(
        eval(&lua, "return host.fs.list(\"box\")"),
        serde_json::json!(["B.md", "a.md", "c.md", "sub"])
    );
}

#[test]
fn mkdir_makes_parents_and_an_existing_directory_is_not_an_error() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.mkdir(\"deep/nest/dir\")").exec().unwrap();
    assert!(setup.workspace().join("deep/nest/dir").is_dir());
    lua.load("host.fs.mkdir(\"deep/nest/dir\")").exec().unwrap();
}

#[test]
fn remove_takes_a_file_a_symlink_or_an_empty_directory() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.write(\"gone.md\", \"x\")")
        .exec()
        .unwrap();
    lua.load("host.fs.remove(\"gone.md\")").exec().unwrap();
    assert!(!setup.workspace().join("gone.md").exists());
    lua.load("host.fs.mkdir(\"empty\")").exec().unwrap();
    lua.load("host.fs.remove(\"empty\")").exec().unwrap();
    assert!(!setup.workspace().join("empty").exists());
    symlink("nope", setup.workspace().join("dangling")).unwrap();
    lua.load("host.fs.remove(\"dangling\")").exec().unwrap();
    assert!(!setup.workspace().join("dangling").exists());
}

#[test]
fn rename_moves_the_file() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.write(\"before.md\", \"moved\")")
        .exec()
        .unwrap();
    lua.load("host.fs.rename(\"before.md\", \"after.md\")")
        .exec()
        .unwrap();
    assert!(!setup.workspace().join("before.md").exists());
    assert_eq!(eval(&lua, "return host.fs.read(\"after.md\")"), "moved");
}

#[test]
fn every_failure_names_its_call_and_its_path() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.write(\"f.md\", \"x\")").exec().unwrap();
    lua.load("host.fs.mkdir(\"dir\")").exec().unwrap();
    lua.load("host.fs.write(\"dir/child.md\", \"x\")")
        .exec()
        .unwrap();
    for (code, op, path) in [
        (
            "return host.fs.read(\"missing.md\")",
            "host.fs.read",
            "missing.md",
        ),
        (
            "host.fs.write(\"no/parent/x.md\", \"x\")",
            "host.fs.write",
            "no/parent/x.md",
        ),
        ("return host.fs.list(\"f.md\")", "host.fs.list", "f.md"),
        ("host.fs.mkdir(\"f.md/kid\")", "host.fs.mkdir", "f.md"),
        ("host.fs.remove(\"dir\")", "host.fs.remove", "dir"),
        (
            "host.fs.rename(\"gone.md\", \"there.md\")",
            "host.fs.rename",
            "gone.md",
        ),
    ] {
        let message = fails(&lua, code);
        assert!(message.contains(op), "{code}: {message}");
        assert!(message.contains(path), "{code}: {message}");
    }
}

#[test]
fn a_non_utf8_path_is_bytes_and_never_panics() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let setup = Setup::new();
    let lua = setup.lua();
    // Branch on the OS's answer, not the target: Linux accepts
    // non-UTF-8 names, macOS refuses them, so probe with std first.
    let probe = setup.workspace().join(OsStr::from_bytes(b"probe-\xff\xfe"));
    let accepted = fs::write(&probe, b"x").is_ok();
    if accepted {
        fs::remove_file(&probe).unwrap();
    }
    if !accepted {
        // macOS: the name reaches no file; every call names its call
        // and never panics.
        assert_eq!(
            eval(
                &lua,
                "return host.fs.stat(\"gone-\" .. string.char(255, 254))"
            ),
            Value::Null
        );
        for code in [
            "return host.fs.read(\"gone-\" .. string.char(255, 254))",
            "host.fs.write(\"gone-\" .. string.char(255, 254), \"x\")",
        ] {
            let message = fails(&lua, code);
            assert!(message.contains("host.fs."), "{code}: {message}");
        }
        let names = eval(&lua, "return host.fs.list(\".\")");
        assert_eq!(names, Value::Array(Vec::new()));
        return;
    }
    // Linux: a non-UTF-8 path round-trips as bytes.
    lua.load("host.fs.write(\"live-\" .. string.char(255, 254), \"x\")")
        .exec()
        .unwrap();
    let back: LuaString = lua
        .load("return host.fs.read(\"live-\" .. string.char(255, 254))")
        .eval()
        .unwrap();
    assert_eq!(back.as_bytes(), b"x");
    assert_eq!(
        eval(
            &lua,
            "return host.fs.stat(\"live-\" .. string.char(255, 254)).kind"
        ),
        "file"
    );
    let list: Table = lua.load("return host.fs.list(\".\")").eval().unwrap();
    let mut found = false;
    for name in list.sequence_values::<LuaString>() {
        if name.unwrap().as_bytes() == b"live-\xff\xfe" {
            found = true;
        }
    }
    assert!(found, "the non-UTF-8 name lists as bytes");
    lua.load("host.fs.remove(\"live-\" .. string.char(255, 254))")
        .exec()
        .unwrap();
}

#[test]
fn data_dir_names_both_directories_and_creates_neither() {
    let setup = Setup::new();
    let lua = setup.lua();
    let machine: String = lua
        .load("return host.data_dir(\"machine\")")
        .eval()
        .unwrap();
    let project: String = lua
        .load("return host.data_dir(\"project\")")
        .eval()
        .unwrap();
    assert_eq!(
        machine,
        setup.home().join("data/fiber.test-notes").to_str().unwrap()
    );
    assert_eq!(
        project,
        setup
            .home()
            .join("projects/p/data/fiber.test-notes")
            .to_str()
            .unwrap()
    );
    assert!(!setup.home().join("data").exists());
    assert!(!setup.home().join("projects").exists());
}

#[test]
fn workspace_files_and_directories_follow_the_process_umask() {
    if !fakes::under_group_writable_umask(concat!(
        module_path!(),
        "::workspace_files_and_directories_follow_the_process_umask"
    )) {
        return;
    }
    use std::os::unix::fs::PermissionsExt as _;

    let setup = Setup::new();
    let fs = setup.fs();
    fs.mkdir(b"ordinary", false).unwrap();
    fs.write(b"ordinary/file", b"data", false).unwrap();
    let directory = setup.workspace().join("ordinary");
    let file = directory.join("file");
    assert_eq!(
        std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o775
    );
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o664
    );
}

#[test]
fn data_files_and_nested_directories_are_private() {
    if !fakes::under_group_writable_umask(concat!(
        module_path!(),
        "::data_files_and_nested_directories_are_private"
    )) {
        return;
    }
    use std::os::unix::fs::PermissionsExt as _;
    let setup = Setup::new();
    let fs = setup.fs();
    for dir in [
        fs.machine_dir.as_ref().unwrap(),
        fs.project_dir.as_ref().unwrap(),
    ] {
        let nested = dir.join("nested");
        fs.mkdir(nested.as_os_str().as_encoded_bytes(), false)
            .unwrap();
        let file = nested.join("file");
        fs.write(file.as_os_str().as_encoded_bytes(), b"data", false)
            .unwrap();
        for directory in [dir, &nested, &dir.parent().unwrap().to_path_buf()] {
            assert_eq!(
                std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert_eq!(
            std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn a_write_inside_each_data_directory_creates_it() {
    let setup = Setup::new();
    let lua = setup.lua();
    lua.load("host.fs.write(host.data_dir(\"machine\") .. \"/m.md\", \"m\")")
        .exec()
        .unwrap();
    assert_eq!(
        fs::read(setup.home().join("data/fiber.test-notes/m.md")).unwrap(),
        b"m"
    );
    lua.load("host.fs.mkdir(host.data_dir(\"project\") .. \"/deep\")")
        .exec()
        .unwrap();
    assert!(
        setup
            .home()
            .join("projects/p/data/fiber.test-notes/deep")
            .is_dir()
    );
}

#[test]
fn a_first_party_extensions_data_directories_are_named_by_its_short_name() {
    let setup = Setup::new();
    let lua = setup.lua_for("github.com/aakshintala/fiber/extensions/memory");
    lua.load("host.fs.write(host.data_dir(\"machine\") .. \"/m.md\", \"m\")")
        .exec()
        .unwrap();
    lua.load("host.fs.write(host.data_dir(\"project\") .. \"/p.md\", \"p\")")
        .exec()
        .unwrap();
    assert_eq!(
        fs::read(setup.home().join("data/memory/m.md")).unwrap(),
        b"m"
    );
    assert_eq!(
        fs::read(setup.home().join("projects/p/data/memory/p.md")).unwrap(),
        b"p"
    );
}

#[test]
fn a_third_party_extensions_data_directory_is_its_slugged_address() {
    let setup = Setup::new();
    let lua = setup.lua_for("github.com/acme/lint");
    let machine: String = lua
        .load("return host.data_dir(\"machine\")")
        .eval()
        .unwrap();
    assert_eq!(
        machine,
        setup
            .home()
            .join("data/github.com-acme-lint")
            .to_str()
            .unwrap()
    );
}

#[test]
fn a_write_elsewhere_creates_nothing_and_a_sibling_prefix_is_outside() {
    let setup = Setup::new();
    let lua = setup.lua();
    let message = fails(&lua, "host.fs.write(\"no/such/parent/x.md\", \"x\")");
    assert!(message.contains("host.fs.write"), "{message}");
    assert!(!setup.workspace().join("no").exists());
    // `data/fiber.test-notes-2` merely shares a prefix with the data
    // directory; it is not inside it.
    lua.globals()
        .set(
            "sibling",
            setup
                .home()
                .join("data/fiber.test-notes-2/x.md")
                .to_str()
                .unwrap(),
        )
        .unwrap();
    let message = fails(&lua, "host.fs.write(sibling, \"x\")");
    assert!(message.contains("host.fs.write"), "{message}");
    assert!(!setup.home().join("data").exists());
    // A `..` that leaves the data directory is not inside it either.
    lua.globals()
        .set(
            "escape",
            setup
                .home()
                .join("data/fiber.test-notes/../other/x.md")
                .to_str()
                .unwrap(),
        )
        .unwrap();
    let message = fails(&lua, "host.fs.write(escape, \"x\")");
    assert!(message.contains("host.fs.write"), "{message}");
    assert!(!setup.home().join("data/fiber.test-notes").exists());
    assert!(!setup.home().join("data/other").exists());
}

#[test]
fn a_bad_or_missing_scope_is_the_scope_error() {
    let setup = Setup::new();
    let lua = setup.lua();
    for code in [
        "return host.data_dir(\"global\")",
        "return host.data_dir()",
        "return host.data_dir(nil)",
    ] {
        let message = fails(&lua, code);
        assert!(
            message.contains("host.data_dir: scope must be \"machine\" or \"project\""),
            "{code}: {message}"
        );
    }
}

#[test]
fn without_a_session_data_dir_raises_and_fs_takes_no_lock() {
    let setup = Setup::new();
    let lua = setup.lua_without_session();
    let message = fails(&lua, "return host.data_dir(\"machine\")");
    assert!(
        message.contains("host.data_dir: this extension has no session"),
        "{message}"
    );
    let absolute = setup.workspace().join("plain.md");
    lua.globals()
        .set("abs", absolute.to_str().unwrap())
        .unwrap();
    lua.load("host.fs.write(abs, \"hi\", { lock = true })")
        .exec()
        .unwrap();
    assert_eq!(fs::read(&absolute).unwrap(), b"hi");
    assert!(setup.locks.calls().is_empty());
}

#[test]
fn a_locked_write_waits_while_the_same_key_is_held() {
    let setup = Setup::new();
    let fs = setup.fs();
    let target = setup.workspace().join("notes/a.md");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let key = target.clone();
    let locks = Arc::clone(&setup.locks);
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let holder = thread::spawn(move || {
        locks.hold(&key, &mut || {
            entered.send(()).unwrap();
            release_rx.recv().expect("the test releases the held key");
        });
    });
    assert!(
        Deadline::after(DEADLINE).recv(&entered_rx).is_ok(),
        "waited {DEADLINE:?} for the holder to be holding the key"
    );
    let (done, done_rx) = mpsc::channel();
    let writer = thread::spawn(move || {
        fs.write(b"notes/a.md", b"hi", true).unwrap();
        done.send(()).unwrap();
    });
    let probe = Arc::clone(&setup.locks);
    let (waiting, waiting_rx) = mpsc::channel();
    thread::spawn(move || {
        while probe.waiting() != 1 {
            thread::yield_now();
        }
        waiting.send(()).unwrap();
    });
    assert!(
        Deadline::after(DEADLINE).recv(&waiting_rx).is_ok(),
        "waited {DEADLINE:?} for the locked write to be waiting"
    );
    assert!(
        done_rx.try_recv().is_err(),
        "the locked write ran while the key was held"
    );
    release.send(()).unwrap();
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "waited {DEADLINE:?} for the locked write to run"
    );
    writer.join().unwrap();
    holder.join().unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"hi");
}

#[test]
fn rename_locks_both_keys_sorted_and_an_unlocked_write_asks_for_none() {
    let setup = Setup::new();
    let fs = setup.fs();
    fs.write(b"z.txt", b"x", false).unwrap();
    assert!(setup.locks.calls().is_empty());
    let workspace = setup.workspace();
    let (done, done_rx) = mpsc::channel();
    thread::spawn(move || {
        fs.rename(b"z.txt", b"a.txt", true).unwrap();
        done.send(()).unwrap();
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "waited {DEADLINE:?} for the locked rename to run"
    );
    assert_eq!(
        setup.locks.calls(),
        [workspace.join("a.txt"), workspace.join("z.txt")]
    );
}

#[test]
fn lock_keys_are_absolute_paths_under_the_workspace() {
    let setup = Setup::new();
    let fs = setup.fs();
    fs::create_dir(setup.workspace().join("notes")).unwrap();
    let (done, done_rx) = mpsc::channel();
    thread::spawn(move || {
        fs.write(b"notes/a.md", b"x", true).unwrap();
        done.send(()).unwrap();
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "waited {DEADLINE:?} for the locked write to run"
    );
    assert_eq!(setup.locks.calls(), [setup.workspace().join("notes/a.md")]);
}

#[test]
fn a_same_path_rename_takes_the_lock_once_and_returns() {
    let setup = Setup::new();
    let fs = setup.fs();
    fs.write(b"a.txt", b"x", false).unwrap();
    let (done, done_rx) = mpsc::channel();
    thread::spawn(move || {
        fs.rename(b"a.txt", b"a.txt", true).unwrap();
        done.send(()).unwrap();
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "waited {DEADLINE:?} for the same-path rename to run"
    );
    assert_eq!(setup.locks.calls(), [setup.workspace().join("a.txt")]);
}

#[test]
fn an_unresolved_alias_pair_rename_holds_both_raw_keys_and_returns() {
    // The fake never resolves paths, so the `..` alias and the plain path
    // are two raw keys: this proves the rename returns with both held, not
    // that one effective key is deduped. The real dedupe is
    // `hold_all_dedupes_paths_that_resolve_to_one_key` in
    // `crates/tools/src/files/locks_tests.rs`.
    let setup = Setup::new();
    let fs = setup.fs();
    fs::create_dir(setup.workspace().join("sub")).unwrap();
    fs.write(b"a.txt", b"x", false).unwrap();
    let (done, done_rx) = mpsc::channel();
    thread::spawn(move || {
        fs.rename(b"sub/../a.txt", b"a.txt", true).unwrap();
        done.send(()).unwrap();
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "waited {DEADLINE:?} for the alias-pair rename to run"
    );
}

#[test]
fn a_read_past_the_memory_cap_names_the_call_the_path_and_the_cap() {
    const CAP: usize = 8;

    let setup = Setup::new();
    let fs = Fs {
        workspace: setup.workspace(),
        locks: Some(setup.locks()),
        machine_dir: None,
        project_dir: None,
        memory_cap: CAP,
    };
    fs::write(setup.workspace().join("small.txt"), "12345678").unwrap();
    assert_eq!(fs.read(b"small.txt").unwrap(), b"12345678");
    fs::write(setup.workspace().join("big.txt"), "123456789").unwrap();
    let (code, message) = fs.read(b"big.txt").unwrap_err();
    assert_eq!(code, contract::ErrorCode::TooLarge);
    assert!(message.contains("host.fs.read"), "{message}");
    assert!(message.contains("big.txt"), "{message}");
    assert!(message.contains(&format!("{CAP} bytes")), "{message}");
}

#[test]
fn only_lock_true_asks_the_lock_when_called_from_lua() {
    let setup = Arc::new(Setup::new());
    let worker = Arc::clone(&setup);
    let (done, done_rx) = mpsc::channel();
    // Lua is not `Send`, so the VM is built on the worker that runs it.
    thread::spawn(move || {
        let lua = worker.lua();
        lua.load(
            r#"host.fs.write("plain.txt", "x")
host.fs.write("off.txt", "x", { lock = false })
host.fs.write("empty.txt", "x", {})"#,
        )
        .exec()
        .unwrap();
        let unlocked = worker.locks.calls();
        lua.load(r#"host.fs.write("on.txt", "x", { lock = true })"#)
            .exec()
            .unwrap();
        done.send((unlocked, worker.locks.calls())).unwrap();
    });
    let Ok((unlocked, locked)) = Deadline::after(DEADLINE).recv(&done_rx) else {
        panic!("waited {DEADLINE:?} for the four writes to run");
    };
    assert!(
        unlocked.is_empty(),
        "a write without `lock = true` asked for {unlocked:?}"
    );
    assert_eq!(locked, [setup.workspace().join("on.txt")]);
}

#[test]
fn stat_through_a_regular_file_raises_rather_than_returning_nil() {
    let setup = Setup::new();
    let lua = setup.lua();
    fs::write(setup.workspace().join("plain"), "x").unwrap();
    let error = fails(&lua, r#"return host.fs.stat("plain/inner")"#);
    assert!(error.contains("host.fs.stat"), "{error}");
    assert!(error.contains("plain/inner"), "{error}");
}

/// The failure a `pcall` of `code` catches: its code and message. The
/// prelude's `pcall` runs the call in a coroutine of its own, so a failure
/// the host raises comes back as its table.
#[track_caller]
fn pcall_of(lua: &Lua, code: &str) -> (String, String) {
    let (ok, err): (bool, LuaValue) = lua
        .load(format!("return pcall(function() {code} end)"))
        .eval()
        .unwrap();
    assert!(!ok, "{code} unexpectedly succeeded");
    let LuaValue::Table(failed) = err else {
        panic!("{code} raised no failure table");
    };
    (failed.get("code").unwrap(), failed.get("message").unwrap())
}

/// The failure a raw `coroutine.resume` of `code` catches: its code and
/// message. The value is the table at its source, not userdata.
#[track_caller]
fn resume_of(lua: &Lua, code: &str) -> (String, String) {
    let (ok, err): (bool, LuaValue) = lua
        .load(format!(
            "return coroutine.resume(coroutine.create(function() {code} end))"
        ))
        .eval()
        .unwrap();
    assert!(!ok, "{code} unexpectedly succeeded");
    let LuaValue::Table(failed) = err else {
        panic!("{code} raised no failure table");
    };
    (failed.get("code").unwrap(), failed.get("message").unwrap())
}

#[test]
fn every_failure_carries_its_code_for_pcall() {
    let setup = Setup::new();
    let lua = setup.lua();
    let clock = fakes::clock::FakeClock::new();
    let deadline = crate::lua::Deadline::new(clock);
    let dir = fakes::TempDir::new("fiber-fs-prelude");
    crate::lua::install_prelude(&lua, &deadline, dir.path().to_path_buf(), crate::MEMORY_CAP)
        .unwrap();
    lua.load("host.fs.write(\"f.md\", \"x\")").exec().unwrap();
    lua.load("host.fs.mkdir(\"dir\")").exec().unwrap();
    lua.load("host.fs.write(\"dir/child.md\", \"x\")")
        .exec()
        .unwrap();
    for (code, lua_code, starts) in [
        (
            "return host.fs.read(\"missing.md\")",
            "not_found",
            "host.fs.read",
        ),
        (
            "host.fs.write(\"no/parent/x.md\", \"x\")",
            "not_found",
            "host.fs.write",
        ),
        (
            "host.fs.rename(\"gone.md\", \"there.md\")",
            "not_found",
            "host.fs.rename",
        ),
        (
            "return host.fs.list(\"f.md\")",
            "unsupported_file",
            "host.fs.list",
        ),
        (
            "host.fs.mkdir(\"f.md/kid\")",
            "unsupported_file",
            "host.fs.mkdir",
        ),
        ("host.fs.remove(\"dir\")", "io_failed", "host.fs.remove"),
    ] {
        let (name, message) = pcall_of(&lua, code);
        assert_eq!(name, lua_code, "{code}");
        assert!(message.starts_with(starts), "{code}: {message}");
    }
}

#[test]
fn a_resumed_failure_is_the_table_at_its_source() {
    let setup = Setup::new();
    let lua = setup.lua();
    for (code, want, starts) in [
        (
            "return host.fs.read(\"missing.md\")",
            "not_found",
            "host.fs.read",
        ),
        (
            "host.fs.write(\"no/parent/x.md\", \"x\")",
            "not_found",
            "host.fs.write",
        ),
    ] {
        let (name, message) = resume_of(&lua, code);
        assert_eq!(name, want, "{code}");
        assert!(message.starts_with(starts), "{code}: {message}");
    }
}

#[test]
fn a_path_that_is_not_a_string_names_the_call() {
    let setup = Setup::new();
    let lua = setup.lua();
    let clock = fakes::clock::FakeClock::new();
    let deadline = crate::lua::Deadline::new(clock);
    let dir = fakes::TempDir::new("fiber-fs-badpath");
    crate::lua::install_prelude(&lua, &deadline, dir.path().to_path_buf(), crate::MEMORY_CAP)
        .unwrap();
    for (call, code) in [
        ("read", "host.fs.read({})"),
        ("write", "host.fs.write(1, \"x\")"),
        ("list", "host.fs.list(1)"),
        ("stat", "host.fs.stat(1)"),
        ("mkdir", "host.fs.mkdir(1)"),
        ("remove", "host.fs.remove(1)"),
        ("rename", "host.fs.rename(1, \"g.md\")"),
        ("rename", "host.fs.rename(\"f.md\", 1)"),
    ] {
        let message: String = lua
            .load(format!(
                "local ok, err = pcall(function() {code} end); return err"
            ))
            .eval()
            .unwrap();
        assert!(
            message.ends_with(&format!("host.fs.{call}: path must be a string")),
            "{code}: {message}"
        );
    }
}

#[test]
fn wrong_arguments_are_strings_and_coded_failures_are_tables() {
    let setup = Setup::new();
    let lua = setup.lua();
    let clock = fakes::clock::FakeClock::new();
    let deadline = crate::lua::Deadline::new(clock);
    let dir = fakes::TempDir::new("fiber-fs-types");
    crate::lua::install_prelude(&lua, &deadline, dir.path().to_path_buf(), crate::MEMORY_CAP)
        .unwrap();
    let kind_of = |code: &str| -> String {
        lua.load(format!(
            "local ok, err = pcall(function() {code} end); return type(err)"
        ))
        .eval()
        .unwrap()
    };
    std::fs::write(setup.workspace().join("f.md"), "x").unwrap();
    std::fs::create_dir(setup.workspace().join("dir")).unwrap();
    std::fs::write(setup.workspace().join("dir/kid.md"), "x").unwrap();
    // Every error in the calling code stays a string (ruling 17): a path,
    // data, options or `lock` of the wrong type, and a bad scope.
    for code in [
        "return host.fs.read({})",
        "host.fs.write(1, \"x\")",
        "host.fs.write(\"f.md\", 1)",
        "host.fs.write(\"f.md\", \"x\", \"yes\")",
        "host.fs.write(\"f.md\", \"x\", { lock = \"yes\" })",
        "host.fs.write(\"f.md\", \"x\", { lock = {} })",
        "host.fs.write(\"f.md\", \"x\", { lock = 1 })",
        "return host.fs.list(1)",
        "return host.fs.stat(1)",
        "host.fs.mkdir(1)",
        "host.fs.mkdir(\"d\", \"yes\")",
        "host.fs.mkdir(\"d\", { lock = \"yes\" })",
        "host.fs.remove(1)",
        "host.fs.remove(\"f.md\", 7)",
        "host.fs.remove(\"f.md\", { lock = {} })",
        "host.fs.rename(1, \"g.md\")",
        "host.fs.rename(\"f.md\", 1)",
        "host.fs.rename(\"f.md\", \"g.md\", \"yes\")",
        "host.fs.rename(\"f.md\", \"g.md\", { lock = 1 })",
        "return host.data_dir(\"elsewhere\")",
        "return host.data_dir(123)",
    ] {
        assert_eq!(kind_of(code), "string", "{code}");
    }
    let message: String = lua
        .load(
            "local ok, err = pcall(host.fs.write, \"f.md\", \"x\", { lock = \"yes\" }); return err",
        )
        .eval()
        .unwrap();
    assert_eq!(message, "host.fs: `lock` must be a boolean");
    // A wrong `lock` refuses before anything is written.
    assert_eq!(
        std::fs::read_to_string(setup.workspace().join("f.md")).unwrap(),
        "x"
    );
    assert!(!setup.workspace().join("d").exists());
    // Every operational failure is a table.
    for code in [
        "return host.fs.read(\"missing.md\")",
        "host.fs.write(\"no/parent/x.md\", \"x\")",
        "return host.fs.list(\"missing.md\")",
        "return host.fs.list(\"f.md\")",
        "host.fs.mkdir(\"f.md/kid\")",
        "host.fs.remove(\"dir\")",
        "host.fs.rename(\"gone.md\", \"there.md\")",
    ] {
        assert_eq!(kind_of(code), "table", "{code}");
    }
    // An absent, nil or boolean `lock` is accepted.
    for code in [
        "host.fs.write(\"f.md\", \"y\")",
        "host.fs.write(\"f.md\", \"y\", {})",
        "host.fs.write(\"f.md\", \"y\", { lock = false })",
        "host.fs.write(\"f.md\", \"y\", { lock = true })",
    ] {
        assert_eq!(kind_of(code), "nil", "{code}");
    }
}
