# #4306 poll-predicate audit

The audit found 14 qualifying rows. The count comes from the `in` rows below, not from the candidate command.

## Scope and rule

The surveyor ruling includes Rust files under every `crates/*/tests/` tree, every Rust source file under `crates/*/src/` so external `#[cfg(test)]` modules cannot be missed, and all Rust files in `crates/fakes/`, `crates/fakes-contract/`, and `crates/support/`. Searching all source files adds production matches; those rows are out because production code is outside this audit.

An `in` row meets both parts of the #4201 R10 rule: a poll or wait predicate can produce a listing/process error, the body discards it, and the false result means not-yet so the poll retries. An error that propagates, maps to settled, or belongs to a one-shot check is out.

## Candidate command and output

The command is deliberately over-inclusive: it is a reproducible starting set, not a semantic classifier. Its anchors find filesystem listings and common process-listing calls. It also catches comments, fixtures, one-shot checks, and production code.

Run from the repository root at base `5f03c0a12d30e1de2415cd1ac52825723e64f3e5`:

```sh
{ rg --files --glob '*.rs' crates/ | rg '^crates/[^/]+/(tests|src)/|^crates/(fakes|fakes-contract|support)/'; } | sort -u | xargs rg --sort path -n --no-heading --glob '*.rs' '(read_dir\s*\(|(?:fakes::|crate::)matching\s*\(|\b(?:processes|list_process(?:es)?|spawn_ps|ps_table|ps_identities|ps_lists|pid_is_zombie)\s*\(|Command::new\(\"ps\"\)|Command::new\(\"pgrep\"\)|/proc/)'
```

The command returned 534 candidate lines in 259 files. Its complete output follows.

```text
crates/cli/src/approve_tests.rs:64:        let dir = fs::read_dir(self.home().join("projects"))
crates/cli/src/approve_tests.rs:68:        dir.and_then(|dir| fs::read_dir(dir).ok())
crates/cli/src/approve_tests.rs:423:    let root = fs::read_dir(setup.home().join("pinned"))
crates/cli/src/config_extension_tests.rs:469:    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
crates/cli/src/doctor/doctor_tests.rs:188:            let mut entries: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap()).collect();
crates/cli/src/extension/approve.rs:150:    for entry in std::fs::read_dir(dir)? {
crates/cli/src/extension_repo_tests.rs:129:        for project in fs::read_dir(self.home().join("projects")).unwrap() {
crates/cli/src/extension_repo_tests.rs:212:            let mut entries: Vec<_> = fs::read_dir(&dir)
crates/cli/src/extension_test.rs:180:    let entries = match fs::read_dir(&tests) {
crates/cli/src/extension_tests.rs:535:    for entry in fs::read_dir(home.join("extensions")).unwrap() {
crates/cli/src/extension_test_tests.rs:468:        while fakes::kill_pid(pid, "0").unwrap() && !pid_is_zombie(pid) {
crates/cli/src/extension_test_tests.rs:486:fn pid_is_zombie(pid: u32) -> bool {
crates/cli/src/extension_test_tests.rs:487:    match fs::read_to_string(format!("/proc/{pid}/stat")) {
crates/cli/src/extension_test_tests.rs:493:        Err(error) => panic!("reading /proc/{pid}/stat: {error}"),
crates/cli/src/extension_test_tests.rs:498:fn pid_is_zombie(pid: u32) -> bool {
crates/cli/src/extension_test_tests.rs:499:    match Command::new("ps")
crates/cli/src/extension_test_tests.rs:560:    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pid_is_zombie(pid)));
crates/cli/src/feedback.rs:343:    let Ok(entries) = fs::read_dir(config::crashes_dir(home)) else {
crates/cli/src/feedback_tests.rs:413:        fs::read_dir(root.path())
crates/cli/src/feedback_tests.rs:437:        assert!(fs::read_dir(root.path()).unwrap().next().is_none());
crates/cli/src/feedback_tests.rs:456:    assert!(fs::read_dir(root.path()).unwrap().next().is_none());
crates/cli/src/hub_service_tests.rs:931:    let names: Vec<_> = fs::read_dir(setup.dir.path().join("units"))
crates/cli/src/hub_status.rs:235:    let entries = match fs::read_dir(&dir) {
crates/cli/src/login/browser_tests.rs:150:    for entry in fs::read_dir(source).unwrap() {
crates/cli/src/mcp_add_tests.rs:236:        let entries = fs::read_dir(&dir).unwrap();
crates/cli/src/models_tests.rs:28:    for entry in std::fs::read_dir(dir).unwrap() {
crates/cli/src/prune/ignored.rs:130:            match std::fs::read_dir(&next) {
crates/cli/src/prune/sessions_tests.rs:545:    let projects: Vec<String> = fs::read_dir(home.join("projects"))
crates/cli/src/prune/worktrees.rs:168:        let Ok(entries) = std::fs::read_dir(&worktrees) else {
crates/cli/src/prune/worktrees.rs:473:    let Ok(projects) = std::fs::read_dir(config::projects_dir(home)) else {
crates/cli/src/update_tests.rs:321:    let home_entries_before = fs::read_dir(&world.home)
crates/cli/src/update_tests.rs:357:        fs::read_dir(&world.home)
crates/cli/src/update_tests.rs:405:        fs::read_dir(world.binary.parent().unwrap())
crates/cli/src/update_tests.rs:411:    let staged_fiber = fs::read_dir(&world.home).unwrap().any(|entry| {
crates/cli/src/update_tests.rs:484:        fs::read_dir(world.binary.parent().unwrap())
crates/config/src/cache.rs:73:    let entries = match fs::read_dir(&dir) {
crates/config/src/credential_file_tests.rs:102:        for entry in fs::read_dir(&dir).unwrap() {
crates/config/src/credential_file_tests.rs:118:    let names: Vec<_> = fs::read_dir(&dir)
crates/config/src/credential_file_tests.rs:156:    let names: Vec<_> = fs::read_dir(&dir)
crates/config/src/credential_file_tests.rs:206:    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
crates/config/src/credential_file_tests.rs:217:    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
crates/config/src/credential_file_tests.rs:259:    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
crates/config/src/credential_origin.rs:310:    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some_and(|entry| entry.is_ok()))
crates/config/src/extension.rs:651:    let entries = match fs::read_dir(&dir) {
crates/config/src/import.rs:634:    let entries = match fs::read_dir(dir) {
crates/config/src/import.rs:1680:        let entries = match fs::read_dir(dir) {
crates/config/src/import.rs:1710:        let entries = fs::read_dir(dir).unwrap();
crates/config/src/lib.rs:754:    let entries = match fs::read_dir(&dir) {
crates/config/src/mcp_tokens_tests.rs:61:        fs::read_dir(dir.path().join("elsewhere")).unwrap().count(),
crates/config/src/secret.rs:279:    let entries = fs::read_dir(&dir).map_err(|source| ConfigError::Io {
crates/config/src/themes.rs:83:    let Ok(entries) = std::fs::read_dir(dir) else {
crates/config/src/write_lock_tests.rs:104:    let mut names: Vec<String> = std::fs::read_dir(dir)
crates/config/src/write/notes_tests.rs:109:        for entry in fs::read_dir(parent).unwrap() {
crates/config/src/write.rs:802:    match fs::read_dir(home.join("projects")) {
crates/config/tests/secrets.rs:76:        fs::read_dir(setup.home().join("credentials"))
crates/config/tests/secrets.rs:110:    assert_eq!(fs::read_dir(setup.home()).unwrap().count(), 0);
crates/config/tests/writes.rs:505:    assert_eq!(fs::read_dir(setup.home()).unwrap().count(), 0);
crates/diag/src/diag/memory.rs:4://! whole sample: Linux reads `/proc/self/status` (`VmHWM` and `VmRSS`)
crates/diag/src/diag/memory.rs:5://! and `/proc/self/io` (`read_bytes` and `write_bytes`); macOS makes one
crates/diag/src/diag/memory.rs:31:    let status = std::fs::read_to_string("/proc/self/status").ok()?;
crates/diag/src/diag/memory.rs:32:    let io = std::fs::read_to_string("/proc/self/io").ok()?;
crates/diag/src/diag/memory.rs:36:/// The combined sample for one `/proc/self/status` and one
crates/diag/src/diag/memory.rs:37:/// `/proc/self/io` read: `None` when any of the four fields is missing
crates/diag/src/diag/memory.rs:87:/// The `key:` line of `/proc/self/status`, already in kB: `None` when it
crates/diag/src/diag/memory.rs:103:/// The `key:` line of `/proc/self/io`, already in bytes: `None` when it
crates/diag/src/diag.rs:734:    let Ok(entries) = fs::read_dir(dir) else {
crates/diag/src/diag_tests.rs:296:    assert_eq!(fs::read_dir(home.path().join("logs")).unwrap().count(), 1);
crates/doors/src/isolation_tests.rs:450:            assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
crates/doors/src/notes.rs:200:    if let Ok(entries) = std::fs::read_dir(workspace.join(".github/workflows")) {
crates/doors/src/sessions.rs:34:    let entries = match fs::read_dir(&run) {
crates/doors/src/sessions.rs:253:        match fs::read_dir(&self.run) {
crates/doors/src/session_tests.rs:773:    fs::read_dir("/dev/fd").unwrap().count()
crates/doors/src/signals_tests.rs:151:    if let Ok(entries) = std::fs::read_dir(home.join("logs")) {
crates/doors/tests/socket.rs:5097:    let mut names: Vec<String> = fs::read_dir(&artifacts)
crates/doors/tests/socket.rs:6371:                for entry in std::fs::read_dir(&path).unwrap() {
crates/extensions/src/git_tests.rs:153:            if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
crates/extensions/src/git_tests.rs:163:                if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
crates/extensions/src/git_tests.rs:247:    let leftovers = fakes::matching(&watching, fakes::MUST_SUCCEED_WITHIN / 2).unwrap();
crates/extensions/src/host/fs.rs:379:        let entries = fs::read_dir(&path).map_err(|err| fail("list", &path, err))?;
crates/extensions/src/installed.rs:175:    let entries = match fs::read_dir(&root) {
crates/extensions/src/installed.rs:262:    let Ok(entries) = fs::read_dir(&root) else {
crates/extensions/src/installed.rs:430:    match fs::read_dir(&projects) {
crates/extensions/src/install.rs:304:    let Ok(entries) = fs::read_dir(&root) else {
crates/extensions/src/install.rs:615:    for entry in fs::read_dir(from).map_err(io(from))? {
crates/extensions/src/install_tests.rs:332:    assert_eq!(fs::read_dir(&got.path).unwrap().count(), 0);
crates/extensions/src/install_tests.rs:626:    let left: Vec<String> = fs::read_dir(home.join("extensions"))
crates/extensions/src/install_tests.rs:811:    let left: Vec<String> = fs::read_dir(home.join("extensions"))
crates/extensions/src/lua_provider.rs:449:            for entry in std::fs::read_dir(&dir)? {
crates/extensions/src/manage.rs:92:        let Ok(entries) = fs::read_dir(dir.join(name)) else {
crates/extensions/src/providers/declared.rs:11:    let entries = match std::fs::read_dir(&path) {
crates/extensions/src/release.rs:79:    if into.read_dir().map_err(io(&into))?.next().is_none() {
crates/extensions/src/release.rs:277:    if fs::read_dir(&docs_dir)
crates/extensions/src/release.rs:422:    for entry in fs::read_dir(dir).map_err(io(dir))? {
crates/extensions/src/release_tests.rs:163:        let mut names: Vec<String> = fs::read_dir(self.held.path())
crates/extensions/src/release_tests.rs:338:    let docs_left = fs::read_dir(&home)
crates/extensions/src/release_tests.rs:358:    fs::read_dir(std::env::temp_dir())
crates/extensions/src/release_tests.rs:605:    assert!(held.path().read_dir().unwrap().next().is_none());
crates/extensions/src/release/unpack_tests.rs:41:        let mut names: Vec<String> = fs::read_dir(self.held.path())
crates/extensions/src/release/unpack_tests.rs:48:        assert_eq!(fs::read_dir(sentinel).unwrap().count(), 0);
crates/extensions/src/repository/declared_tests.rs:615:            if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
crates/extensions/src/repository/declared_tests.rs:625:                if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
crates/extensions/src/repository/declared_tests.rs:735:            let leftovers = fakes::matching(&marker, fakes::MUST_SUCCEED_WITHIN / 2).unwrap();
crates/extensions/src/repository/offer_tests.rs:247:    let copies = fs::read_dir(repo.home().join("pinned"))
crates/extensions/src/repository/project.rs:335:        let mut paths: Vec<PathBuf> = match fs::read_dir(&root) {
crates/extensions/src/repository/servers_tests.rs:282:    let entries: Vec<_> = fs::read_dir(repo.home()).unwrap().collect();
crates/extensions/src/repository/store_remove_tests.rs:313:            fs::read_dir(&home).is_err(),
crates/extensions/src/repository/store_remove_tests.rs:336:    assert!(fs::read_dir(&home).is_err());
crates/extensions/src/repository/store_remove_tests.rs:348:    let mut entries: Vec<String> = fs::read_dir(home.join("pinned"))
crates/extensions/src/repository/store.rs:335:        match fs::read_dir(&projects) {
crates/extensions/src/repository/store.rs:355:                        match fs::read_dir(&dir) {
crates/extensions/src/repository/store.rs:376:        match fs::read_dir(&global) {
crates/extensions/src/repository/store.rs:821:        let (_, hash, body) = fs::read_dir(self.approvals(kind))
crates/extensions/src/repository/store_tests.rs:64:    let Ok(entries) = fs::read_dir(repo.home().join("pinned")) else {
crates/extensions/src/repository/store_tests.rs:78:    let Ok(entries) = fs::read_dir(repo.home().join("pinned")) else {
crates/extensions/src/repository/store_tests.rs:227:    fs::read_dir(dir)
crates/extensions/src/repository/store_tests.rs:279:    assert!(fs::read_dir(approvals_dir(&repo, true)).unwrap().all(|e| {
crates/extensions/src/repository/store_tests.rs:725:    assert!(fs::read_dir(&dir).is_err());
crates/extensions/src/repository/store_tests.rs:742:    let names: Vec<String> = fs::read_dir(&dir)
crates/extensions/src/update.rs:258:    let keeper = fs::read_dir(&binary_dir)
crates/extensions/src/update_tests.rs:383:                    for entry in fs::read_dir(&dir).unwrap() {
crates/extensions/src/update_tests.rs:900:    let fresh: Vec<PathBuf> = fs::read_dir(setup.home())
crates/extensions/src/update_tests.rs:1121:        fs::read_dir(&keeper_dir).unwrap().next().is_none(),
crates/extensions/src/update_tests.rs:1841:    let mut dirs: Vec<String> = fs::read_dir(&root)
crates/extensions/tests/common/mod.rs:40:    for entry in std::fs::read_dir(dir).unwrap() {
crates/extensions/tests/common/mod.rs:112:        if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
crates/extensions/tests/common/mod.rs:122:            if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
crates/extensions/tests/common/mod.rs:759:    let mut names: Vec<String> = fs::read_dir(depends_home(setup, digest).join("extensions"))
crates/extensions/tests/common/mod.rs:808:    let mut names: Vec<String> = fs::read_dir(dir)
crates/extensions/tests/git_install.rs:73:    let mut found: Vec<String> = fs::read_dir(setup.home().join("extensions"))
crates/extensions/tests/git_install.rs:1007:    let left: Vec<String> = fs::read_dir(setup.home().join("extensions"))
crates/extensions/tests/git_install.rs:1729:    let mut found: Vec<String> = fs::read_dir(setup.home().join("extensions"))
crates/extensions/tests/git_install.rs:2261:    let leftovers = fakes::matching(unique, fakes::MUST_SUCCEED_WITHIN / 2).unwrap();
crates/extensions/tests/host_script.rs:99:    for entry in fs::read_dir(source).unwrap() {
crates/extensions/tests/install.rs:18:    let Ok(entries) = fs::read_dir(home.join("extensions")) else {
crates/extensions/tests/install.rs:239:    let leftovers = fakes::matching(&watching, fakes::MUST_SUCCEED_WITHIN / 2).unwrap();
crates/extensions/tests/models.rs:1234:        let leftovers: Vec<_> = std::fs::read_dir(cache.parent().unwrap())
crates/extensions/tests/oauth.rs:1353:    assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
crates/extensions/tests/pinned_copy.rs:334:    let leftovers = fakes::matching(&watching, fakes::MUST_SUCCEED_WITHIN / 2).unwrap();
crates/extensions/tests/pinned_depends.rs:157:        let mut entries: Vec<_> = fs::read_dir(&top).unwrap().map(Result::unwrap).collect();
crates/extensions/tests/release.rs:180:        for entry in fs::read_dir(dir).unwrap() {
crates/extensions/tests/release.rs:307:    let left: Vec<String> = fs::read_dir(&home)
crates/extensions/tests/repository_load.rs:91:        let mut entries: Vec<_> = fs::read_dir(&dir)
crates/extensions/tests/repository_load.rs:1239:    for entry in fs::read_dir(&root).unwrap() {
crates/extensions/tests/repository_load.rs:1924:            let mut entries: Vec<_> = fs::read_dir(&dir)
crates/extensions/tests/repository_load.rs:1954:        let entries = match fs::read_dir(&dir) {
crates/fakes/src/children_tests.rs:169:    let output = Command::new("ps")
crates/fakes/src/hold_tests.rs:149:        move || match crate::matching(&listed, wait.left() / 2) {
crates/fakes/src/hold_tests.rs:332:        let with = match crate::matching(&fragment, wait.left() / 2) {
crates/fakes/src/hold_tests.rs:338:        let table = match ps_table() {
crates/fakes/src/hold_tests.rs:405:fn ps_table() -> io::Result<Vec<(u32, u32, String)>> {
crates/fakes/src/hold_tests.rs:406:    let child = Command::new("ps")
crates/fakes/src/process_group.rs:291:    let pgrep = Command::new("pgrep")
crates/fakes/src/temp_dir.rs:247:    let mut child = match Command::new("ps")
crates/fakes/src/temp_dir.rs:306:    let Ok(entries) = fs::read_dir(path) else {
crates/fakes/src/temp_dir.rs:390:    let entries = fs::read_dir("/proc")?;
crates/fakes/src/temp_dir.rs:420:    let Ok(fds) = fs::read_dir(proc.join("fd")) else {
crates/fakes/src/temp_dir.rs:616:    let entries = fs::read_dir(parent).unwrap_or_else(|error| {
crates/fakes/src/temp_dir_tests.rs:59:        fs::read_dir(path).unwrap().count(),
crates/fakes/src/temp_dir_tests.rs:159:    assert_eq!(fs::read_dir(&got).unwrap().count(), 0);
crates/fakes/tests/child_env_scan.rs:62:    for entry in std::fs::read_dir(directory)? {
crates/hub/src/connection_tests.rs:4267:    let sockets = fs::read_dir(temp.dir.join("run")).map_or(0, Iterator::count);
crates/hub/src/delete_tests.rs:715:        for entry in fs::read_dir(&path).unwrap() {
crates/hub/src/devices.rs:34:    let entries = match fs::read_dir(home.join("hub").join("devices")) {
crates/hub/src/devices.rs:197:    let entries = match fs::read_dir(home.join("hub/devices")) {
crates/hub/src/directories.rs:27:    if let Ok(entries) = fs::read_dir(&path) {
crates/hub/src/directories_tests.rs:169:    if fs::read_dir(&denied).is_ok() {
crates/hub/src/fake.rs:617:    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
crates/hub/src/feed.rs:553:        let names: BTreeSet<String> = fs::read_dir(self.home.join("run"))
crates/hub/src/pairing.rs:447:        let entries = match std::fs::read_dir(hub.home.join("hub/devices")) {
crates/hub/src/sessions_stop.rs:353:    let dir = match fs::read_dir(hub.home.join("run")) {
crates/jobs/src/delegate/message_resume_tests.rs:887:    let pids = fakes::matching("fiber-message-dropped", MUST_SUCCEED_WITHIN).unwrap();
crates/jobs/src/delegate/run_tests.rs:1426:                let out = std::process::Command::new("ps")
crates/jobs/src/registry_tests.rs:207:        std::fs::read_dir(&artifacts).unwrap().next().is_none(),
crates/jobs/src/tool_tests.rs:2061:fn spawn_ps(args: &[&str]) -> mpsc::Receiver<std::io::Result<std::process::Output>> {
crates/jobs/src/tool_tests.rs:2065:        let output = Command::new("ps").args(&owned).output();
crates/jobs/src/tool_tests.rs:2268:        let listing = spawn_ps(&["-e", "-o", "pgid=,stat=,comm="]);
crates/jobs/src/tool_tests.rs:2300:    let listing = spawn_ps(&["-e", "-o", "pid=,pgid=,stat="]);
crates/jobs/src/tool_tests.rs:2331:    let listing = spawn_ps(&["-e", "-o", "pid=,ppid=,pgid=,comm="]);
crates/log/src/artifact_tests.rs:457:    let siblings: Vec<_> = fs::read_dir(log.dir().join("artifacts"))
crates/log/src/artifact_tests.rs:490:    let siblings: Vec<_> = fs::read_dir(&dir)
crates/log/src/crash_tests.rs:291:    let mut entries: Vec<String> = std::fs::read_dir(&home)
crates/log/src/crash_tests.rs:297:    let mut crashes: Vec<String> = std::fs::read_dir(home.join("crashes"))
crates/log/src/escalations/place.rs:28:    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
crates/log/src/escalations/place.rs:48:    let Ok(entries) = std::fs::read_dir(sessions) else {
crates/log/src/export.rs:64:    let entries = match fs::read_dir(source) {
crates/log/src/export_tests.rs:123:    assert_eq!(fs::read_dir(&artifacts).unwrap().count(), 0);
crates/log/src/export_tests.rs:225:    for entry in fs::read_dir(target.join("artifacts")).unwrap() {
crates/log/src/name.rs:22:    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
crates/log/src/name.rs:67:    let projects = std::fs::read_dir(home.join("projects")).ok()?;
crates/log/src/read.rs:149:    let mut projects: Vec<(String, PathBuf)> = std::fs::read_dir(home.join("projects"))
crates/log/src/resolve.rs:26:    let entries = std::fs::read_dir(sessions).ok()?;
crates/log/src/resolve.rs:86:    let entries = match std::fs::read_dir(sessions) {
crates/log/src/scan.rs:40:    let Ok(entries) = std::fs::read_dir(sessions) else {
crates/log/src/scan.rs:73:    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
crates/log/src/scan.rs:458:        let Ok(entries) = std::fs::read_dir(&next) else {
crates/log/src/search.rs:322:    match std::fs::read_dir(path) {
crates/log/src/search/session.rs:117:    let entries = match std::fs::read_dir(&path) {
crates/log/src/search_tests.rs:535:    let mut entries = fs::read_dir(home.path()).unwrap();
crates/log/tests/writing.rs:30:    let mut entries: Vec<String> = fs::read_dir(&dir)
crates/loop/src/hooks_tests.rs:301:            for entry in std::fs::read_dir(&dir).unwrap() {
crates/loop/src/hooks_tests.rs:810:            || std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/hooks_tests.rs:1948:    let entries: Vec<_> = std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/hooks_tests.rs:1979:    let entries: Vec<_> = std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/hooks_tests.rs:2007:    let entries: Vec<_> = std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/hooks_tests.rs:2067:    let entries: Vec<_> = std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/hooks_tests.rs:2165:        std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/hooks_tests.rs:2277:            || std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/hooks_tests.rs:2621:        std::fs::read_dir(ran.session.join("artifacts"))
crates/loop/src/jobs_tests.rs:6128:    let siblings: Vec<_> = std::fs::read_dir(world.dir.join("artifacts"))
crates/loop/src/jobs_tests.rs:6161:    let siblings: Vec<_> = std::fs::read_dir(&dir)
crates/loop/src/skills.rs:272:    let entries = match std::fs::read_dir(dir) {
crates/loop/src/skills.rs:360:        let entries = match std::fs::read_dir(&source) {
crates/loop/src/status_tests.rs:3349:                let tid = std::fs::read_link("/proc/thread-self")
crates/loop/src/status_tests.rs:3379:    let stat_path = format!("/proc/self/task/{tid}/stat");
crates/loop/src/timing_tests.rs:1550:    let moved = std::fs::read_dir(&artifacts)
crates/loop/src/timing_tests.rs:1880:    let moved = std::fs::read_dir(&artifacts)
crates/loop/tests/reviewer_eval.rs:1715:    let events = fs::read_dir(dir)
crates/loop/tests/reviewer_eval.rs:1742:    fs::read_dir(dir)
crates/loop/tests/rewind.rs:3187:        let mut listed: Vec<String> = fs::read_dir(&home)
crates/loop/tests/rewind.rs:3205:        let mut entries: Vec<String> = fs::read_dir(&home)
crates/loop/tests/support/review.rs:1254:        let mut files: Vec<PathBuf> = std::fs::read_dir(path)
crates/main/src/builtin_tests.rs:1852:    match fakes::matching("sleep 60", fakes::MUST_SUCCEED_WITHIN) {
crates/main/src/case/run_tests.rs:26:    let leftovers: Vec<std::path::PathBuf> = fs::read_dir(&home)
crates/main/src/configure/login_tests.rs:721:        for entry in fs::read_dir(source).unwrap() {
crates/main/src/configure/remote_tests.rs:1495:            assert!(!credentials.exists() || fs::read_dir(credentials).unwrap().next().is_none());
crates/main/src/mcp_servers/repository_servers_tests.rs:640:        fs::read_dir(home.path()).unwrap().next().is_none(),
crates/main/src/reload_tests.rs:484:    if let Ok(entries) = std::fs::read_dir(root) {
crates/main/src/reload_tests.rs:2012:        let mut files: Vec<_> = std::fs::read_dir(&cache_dir)
crates/main/src/reload_tests.rs:2054:    let mut cache_after: Vec<(String, Vec<u8>)> = std::fs::read_dir(&cache_dir)
crates/main/src/test_support.rs:10:    for entry in std::fs::read_dir(dir).unwrap() {
crates/main/src/timing_tests.rs:169:    let mut files: Vec<_> = std::fs::read_dir(&logs)
crates/main/src/timing_tests.rs:197:    let mut files: Vec<_> = std::fs::read_dir(&logs)
crates/main/src/tui_extensions.rs:479:        let entries = match std::fs::read_dir(&root) {
crates/main/tests/commands/archive.rs:95:    let mut ids: Vec<String> = fs::read_dir(sessions_dir(setup))
crates/main/tests/commands/archive.rs:456:                    fs::read_dir(directory)
crates/main/tests/commands/archive.rs:617:    let latest = fs::read_dir(sessions_dir_in(a, &other))
crates/main/tests/commands/archive.rs:822:    let mut other_ids: Vec<String> = fs::read_dir(sessions_dir_in(&setup, &other))
crates/main/tests/commands/change_workspace.rs:91:    fs::read_dir(setup.home().join("projects"))
crates/main/tests/commands/change_workspace.rs:354:    let Ok(projects) = fs::read_dir(home.join("projects")) else {
crates/main/tests/commands/change_workspace.rs:358:        let Ok(sessions) = fs::read_dir(project.path().join("sessions")) else {
crates/main/tests/commands/change_workspace.rs:402:        let listed = match fakes::matching(&held_text, wait.left() / 2) {
crates/main/tests/commands/change_workspace.rs:769:            fs::read_dir(&approvals).unwrap().count() > 0,
crates/main/tests/commands/change_workspace.rs:1417:        if let Ok(keys) = fs::read_dir(&projects) {
crates/main/tests/commands/change_workspace.rs:1420:                let Ok(ids) = fs::read_dir(&sessions) else {
crates/main/tests/commands/clear.rs:55:    let entries = match fs::read_dir(dir) {
crates/main/tests/commands/clear.rs:175:        !fakes::matching("wait.sh", setup.deadline.left() / 2)
crates/main/tests/commands/delete.rs:355:    let entries = match fs::read_dir(dir) {
crates/main/tests/commands/diagnostics.rs:52:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/commands/feedback.rs:407:    fs::read_dir(setup.root.path())
crates/main/tests/commands/import.rs:494:            for entry in fs::read_dir(&path).unwrap() {
crates/main/tests/commands/import.rs:519:    for entry in fs::read_dir(source).unwrap() {
crates/main/tests/commands/install_script.rs:208:            fs::read_dir(self.path("tmp")).unwrap().count(),
crates/main/tests/commands/install_script.rs:226:        let left: Vec<_> = fs::read_dir(dest)
crates/main/tests/commands/install_script.rs:334:            assert_eq!(fs::read_dir(setup.dest()).unwrap().count(), 1);
crates/main/tests/commands/install_script.rs:998:            fs::read_dir(self.path("tmp")).unwrap().count(),
crates/main/tests/commands/name_session.rs:74:        for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/commands/prune.rs:686:    let mut found: Vec<String> = fs::read_dir(dir)
crates/main/tests/commands/prune.rs:973:    fs::read_dir(setup.home().join("approvals"))
crates/main/tests/commands/release_pack.rs:1005:    for entry in fs::read_dir(home.join("extensions")).unwrap() {
crates/main/tests/commands/setup.rs:119:            let Ok(entries) = fs::read_dir(&dir) else {
crates/main/tests/commands/setup.rs:267:    assert_eq!(fs::read_dir(setup.home()).unwrap().count(), 0);
crates/main/tests/commands/slash_aliases.rs:281:        fs::read_dir(&run)
crates/main/tests/commands/startup_log.rs:56:        let mut names: Vec<String> = fs::read_dir(self.home().join("logs"))
crates/main/tests/commands/update.rs:403:    let home_before = fs::read_dir(&home)
crates/main/tests/commands/update.rs:437:        fs::read_dir(&home)
crates/main/tests/delegation/ask.rs:2672:    let installed = fs::read_dir(&root).is_ok_and(|entries| {
crates/main/tests/delegation/ask_worktree.rs:323:    let empty = !worktrees.exists() || fs::read_dir(&worktrees).unwrap().count() == 0;
crates/main/tests/delegation/ask_worktree.rs:385:    let empty = !worktrees.exists() || fs::read_dir(&worktrees).unwrap().count() == 0;
crates/main/tests/delegation/ask_worktree.rs:422:    let empty = !worktrees.exists() || fs::read_dir(&worktrees).unwrap().count() == 0;
crates/main/tests/delegation/delegates.rs:4791:    let entries: Vec<_> = std::fs::read_dir(ask_sessions(&setup))
crates/main/tests/delegation/delegates.rs:5050:    assert_eq!(fs::read_dir(ask_sessions(&setup)).unwrap().count(), 1);
crates/main/tests/delegation/delegates.rs:7100:                    assert!(!fs::read_dir(&selected_worktrees).unwrap().any(|entry| entry.unwrap().path().is_dir()), "the first clean run removed its worktree");
crates/main/tests/delegation/delegates.rs:7116:                fs::read_dir(&child_worktrees)
crates/main/tests/delegation/delegates.rs:7949:    let slug = fs::read_dir(&data)
crates/main/tests/delegation/delegates.rs:8032:        for entry in fs::read_dir(&data).unwrap() {
crates/main/tests/delegation/delegates.rs:11143:    let Ok(entries) = fs::read_dir(&sessions) else {
crates/main/tests/extension_host/extension_callback_shutdown.rs:364:        for entry in fs::read_dir(&logs_dir).unwrap() {
crates/main/tests/extension_host/extension_callback_shutdown.rs:381:    let mut command = Command::new("ps");
crates/main/tests/extension_host/extension_codemode.rs:425:        !artifacts.exists() || std::fs::read_dir(&artifacts).unwrap().next().is_none(),
crates/main/tests/extension_host/extension_diagnostics.rs:187:    let mut files: Vec<_> = fs::read_dir(&logs)
crates/main/tests/extension_host/extension_test.rs:59:        fs::read_dir(temp_root).unwrap().count(),
crates/main/tests/extension_host/extension_update_all.rs:147:        for entry in std::fs::read_dir(package("opencode").join("providers")).unwrap() {
crates/main/tests/extension_host/hooks_offer.rs:75:    let entries = match fs::read_dir(dir) {
crates/main/tests/extension_host/hooks.rs:680:            || fs::read_dir(dir.join("artifacts"))
crates/main/tests/extension_host/hooks.rs:1831:        for entry in fs::read_dir(&next).unwrap() {
crates/main/tests/extension_host/process_extensions.rs:71:    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
crates/main/tests/extension_host/process_extensions.rs:75:        let Ok(sessions) = std::fs::read_dir(project.path().join("sessions")) else {
crates/main/tests/extension_host/process_extensions.rs:1074:    let committed = std::fs::read_dir(&sessions)
crates/main/tests/extension_host/process_extensions.rs:1080:                    .read_dir()
crates/main/tests/extension_host/repository_hooks.rs:451:    let approvals: Vec<String> = fs::read_dir(setup.home().join("projects"))
crates/main/tests/extension_host/repository_hooks.rs:453:        .flat_map(|e| fs::read_dir(e.unwrap().path().join("approvals")).unwrap())
crates/main/tests/extension_host/repository_load.rs:217:    let mut copies: Vec<_> = fs::read_dir(setup.home().join("pinned"))
crates/main/tests/extension_host/repository_load.rs:327:    let mut keys: Vec<_> = fs::read_dir(setup.home().join("projects"))
crates/main/tests/extension_host/repository_load.rs:332:    let approvals: Vec<_> = fs::read_dir(keys.pop().unwrap().join("approvals"))
crates/main/tests/extension_host/repository_load.rs:497:    let approvals: Vec<_> = fs::read_dir(setup.home().join("projects"))
crates/main/tests/extension_host/repository_load.rs:499:        .flat_map(|entry| fs::read_dir(entry.unwrap().path().join("approvals")).unwrap())
crates/main/tests/extension_host/repository_servers.rs:267:        let mut names: Vec<String> = fs::read_dir(self.home().join("approvals"))
crates/main/tests/extension_host/skill.rs:610:        for entry in fs::read_dir(&path).unwrap() {
crates/main/tests/extension_host/skill.rs:736:        for entry in fs::read_dir(&path).unwrap() {
crates/main/tests/hub_daemon/changed_files_remote.rs:427:    let sockets: Vec<String> = fs::read_dir(world.a.home().join("run"))
crates/main/tests/hub_daemon/hub_environment.rs:111:    let log = fs::read_dir(&projects)
crates/main/tests/hub_daemon/hub_exit_window.rs:128:        fakes::matching(
crates/main/tests/hub_daemon/hub_exit_window.rs:1113:    let sessions = fs::read_dir(&projects)
crates/main/tests/hub_daemon/hub_exit_window.rs:1117:            fs::read_dir(path)
crates/main/tests/hub_daemon/hub_prune.rs:176:        let Ok(entries) = fs::read_dir(&next) else {
crates/main/tests/hub_daemon/hub_remote_terminal.rs:116:    let projects = fs::read_dir(home.join("projects")).unwrap();
crates/main/tests/hub_daemon/hub_remote_terminal.rs:122:        for session in fs::read_dir(&sessions).unwrap().flatten() {
crates/main/tests/hub_daemon/hub_remote_terminal.rs:552:    let sockets: Vec<String> = fs::read_dir(world.a.home().join("run"))
crates/main/tests/hub_daemon/hub_remote_terminal.rs:657:    let sockets: Vec<String> = fs::read_dir(world.a.home().join("run"))
crates/main/tests/hub_daemon/hub_resume.rs:130:        let log = fs::read_dir(projects)
crates/main/tests/hub_daemon/hub.rs:97:    let projects: Vec<_> = fs::read_dir(setup.home().join("projects"))
crates/main/tests/hub_daemon/hub.rs:106:    let sessions = fs::read_dir(
crates/main/tests/hub_daemon/hub_start_overrides.rs:38:    let path = std::fs::read_dir(setup.home().join("projects"))
crates/main/tests/hub_daemon/hub_start_overrides.rs:194:                std::fs::read_dir(&run).unwrap().all(|entry| !entry
crates/main/tests/hub_daemon/hub_start_overrides.rs:203:            std::fs::read_dir(&workspace).unwrap().next().is_none(),
crates/main/tests/hub_daemon/hub_start_worktree.rs:248:    let events = fs::read_dir(setup.home().join("projects"))
crates/main/tests/hub_daemon/hub_status.rs:57:        for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/hub_daemon/keeper.rs:276:    let listing = fakes::matching(pattern, std::time::Duration::from_millis(2_500));
crates/main/tests/hub_daemon/keeper.rs:1280:        let child = std::process::Command::new("ps")
crates/main/tests/hub_daemon/keeper.rs:1430:    let old_keeper = fakes::matching(&fixture.keeper_pattern, setup.deadline.left())
crates/main/tests/hub_daemon/keeper.rs:1469:    let new_keeper = fakes::matching(&fixture.keeper_pattern, setup.deadline.left())
crates/main/tests/hub_daemon/keeper.rs:1903:    fs::read_dir(format!("/proc/{pid}/fd"))
crates/main/tests/hub_daemon/keeper.rs:2612:    let keeper = fakes::matching(&fixture.bound.keeper_pattern, setup.deadline.left())
crates/main/tests/hub_daemon/keeper.rs:3843:        !fakes::matching(&keeper_pattern, setup.deadline.left() / 2)
crates/main/tests/hub_daemon/keeper.rs:3849:        !fakes::matching(&marker, setup.deadline.left() / 2)
crates/main/tests/hub_daemon/keeper.rs:3940:        fakes::matching(&keeper_pattern, setup.deadline.left() / 2)
crates/main/tests/hub_daemon/keeper_version.rs:215:        !fakes::matching(&keeper_pattern, fakes::MUST_SUCCEED_WITHIN)
crates/main/tests/hub_daemon/shutdown.rs:115:            for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/hub_daemon/shutdown.rs:138:            for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/hub_daemon/shutdown.rs:381:    let entries: Vec<PathBuf> = fs::read_dir(home.join("logs"))
crates/main/tests/hub_daemon/socket.rs:560:    let projects: Vec<_> = fs::read_dir(setup.home().join("projects"))
crates/main/tests/hub_daemon/support_helpers.rs:1132:        move || match fakes::matching(&listed, wait.left() / 2) {
crates/main/tests/hub_daemon/support_helpers.rs:1141:            fakes::matching(&pattern, fakes::MUST_SUCCEED_WITHIN / 2)
crates/main/tests/hub_daemon/support_helpers.rs:1324:    // Reading the holder's wait state instead (`/proc/<pid>/stat` or
crates/main/tests/hub_daemon/support_helpers.rs:1347:        move || match fakes::matching(&listed, wait.left() / 2) {
crates/main/tests/main_journeys/delegate_steering.rs:49:        let Ok(entries) = std::fs::read_dir(&sessions) else {
crates/main/tests/main_journeys.rs:1826:    let mut ids: Vec<PathBuf> = fs::read_dir(&dir)
crates/main/tests/main_journeys.rs:3211:    fs::read_dir(dir)
crates/main/tests/providers/credential_signals.rs:315:    let mut command = Command::new("ps");
crates/main/tests/providers/credential_signals.rs:729:    for entry in fs::read_dir(&logs).map_err(|error| format!("{}: {error}", logs.display()))? {
crates/main/tests/providers/credential_timeout.rs:66:        for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/providers/databricks.rs:828:    for entry in std::fs::read_dir(&logs).unwrap() {
crates/main/tests/providers/live_codex.rs:41:    let mut labels: Vec<String> = std::fs::read_dir(home.join("credentials").join("codex"))
crates/main/tests/providers/login.rs:284:            for entry in fs::read_dir(dir).unwrap() {
crates/main/tests/providers/login.rs:1232:    for entry in fs::read_dir(root.join("providers")).unwrap() {
crates/main/tests/providers/model_picker_keys.rs:269:    let dirs: Vec<_> = fs::read_dir(&sessions)
crates/main/tests/providers/model_picker_keys.rs:722:    let mut files: Vec<_> = fs::read_dir(&logs)
crates/main/tests/providers/model_picker_name.rs:29:    match std::fs::read_dir(&logs) {
crates/main/tests/providers/models.rs:696:        fakes::matching(&setup.refresh_pattern(), setup.deadline.left() / 2),
crates/main/tests/providers/model_switch.rs:1787:        let mut keys: Vec<PathBuf> = fs::read_dir(&dir)
crates/main/tests/providers/provider_diagnostics.rs:56:    let mut files: Vec<_> = fs::read_dir(&logs)
crates/main/tests/screen_looks/item_views_look.rs:173:        move || match fakes::matching(&listed, wait.left() / 2) {
crates/main/tests/screen_looks/item_views_look.rs:234:    let entries = match fs::read_dir(sessions) {
crates/main/tests/screen_looks/look.rs:776:        !hub_gone(&socket, &home, &mut || list_processes(deadline.left())),
crates/main/tests/screen_looks/look.rs:793:        hub_gone(&socket, &home, &mut || list_processes(deadline.left())),
crates/main/tests/screen_looks/rail_look.rs:243:    let entries = match fs::read_dir(sessions) {
crates/main/tests/screen_looks/search_look.rs:1051:    let entries = match fs::read_dir(sessions) {
crates/main/tests/screen_looks/search_look.rs:1088:    let entries = match fs::read_dir(sessions) {
crates/main/tests/screen_looks/search_look.rs:1113:    let entries = match fs::read_dir(sessions) {
crates/main/tests/screen_looks/shell_look.rs:312:    for project in fs::read_dir(home.join("projects")).unwrap().flatten() {
crates/main/tests/screen_looks/shell_look.rs:314:        if let Ok(entries) = fs::read_dir(&sessions) {
crates/main/tests/screen_looks/swapped_panels_look.rs:1273:    let installed: Vec<PathBuf> = fs::read_dir(&root)
crates/main/tests/screens/ask_user_form.rs:868:    let pids = fakes::matching(&session_match, hubbed.setup.deadline.left() / 2).unwrap();
crates/main/tests/screens/inline_images.rs:186:    let mut ids: Vec<PathBuf> = fs::read_dir(&dir)
crates/main/tests/screens/inline_images.rs:651:        move || match fakes::matching(&marker, wait.left() / 2) {
crates/main/tests/screens/journeys.rs:497:    if let Ok(entries) = fs::read_dir(&logs) {
crates/main/tests/screens/journeys.rs:530:            support::pty::hub_pids(&support::pty::list_processes(Duration::from_secs(2)), &home);
crates/main/tests/screens/pty_sync_output.rs:535:        std::fs::read_dir(support::session_dir(&setup, &id).join("artifacts"))
crates/main/tests/screens/steer_drawn.rs:97:    let Ok(files) = fs::read_dir(home.join("logs")) else {
crates/main/tests/screens/terminal_overrides.rs:77:    let mut ids: Vec<String> = fs::read_dir(sessions(setup))
crates/main/tests/screens/terminal.rs:125:    let mut ids: Vec<String> = fs::read_dir(sessions(setup))
crates/main/tests/screens/terminal.rs:993:        if let Ok(entries) = fs::read_dir(&sessions) {
crates/main/tests/screens/terminal.rs:995:                if let Ok(files) = fs::read_dir(entry.path().join("artifacts")) {
crates/main/tests/screens/terminal.rs:2562:    let live: Vec<String> = fs::read_dir(&sessions)
crates/main/tests/screens/terminal.rs:2703:    if let Ok(dirs) = fs::read_dir(&sessions) {
crates/main/tests/screens/terminal.rs:2726:    let mut entries: Vec<String> = fs::read_dir(sessions(setup))
crates/main/tests/screens/terminal.rs:3751:        fs::read_dir(&dir).is_ok_and(|entries| entries.count() == 2)
crates/main/tests/screens/tui_context_after_cd.rs:36:        if let Ok(keys) = fs::read_dir(&projects) {
crates/main/tests/screens/tui_context_after_cd.rs:39:                let Ok(ids) = fs::read_dir(&sessions) else {
crates/main/tests/screens/workspace_picker.rs:32:    let projects = fs::read_dir(setup.home().join("projects")).unwrap();
crates/main/tests/screens/workspace_picker.rs:38:        for session in fs::read_dir(&sessions).unwrap().flatten() {
crates/main/tests/session_turns/reload.rs:890:            for entry in fs::read_dir(&path).unwrap() {
crates/main/tests/session_turns/rewind.rs:86:    fs::read_dir(setup.home().join("projects"))
crates/main/tests/session_turns/rewind.rs:830:    let sessions: Vec<_> = fs::read_dir(&directory)
crates/main/tests/session_turns/rewind.rs:846:        fs::read_dir(&directory)
crates/main/tests/session_turns/session_command.rs:1393:        fs::read_dir(&dir).unwrap().count(),
crates/main/tests/session_turns/session_search.rs:172:        for entry in fs::read_dir(&next).unwrap() {
crates/main/tests/session_turns/sessions_search.rs:350:        for entry in fs::read_dir(&next).unwrap() {
crates/main/tests/support/hub_start.rs:93:/// Per-thread park state for `pid` from `/proc/<pid>/task`: each thread's
crates/main/tests/support/hub_start.rs:98:/// reads from `/proc/<pid>/stat` instead: only a stat read observes it,
crates/main/tests/support/hub_start.rs:103:    match fs::read_dir(format!("/proc/{pid}/task")) {
crates/main/tests/support/hub_start.rs:114:    let zombie = fs::read_to_string(format!("/proc/{pid}/stat"))
crates/main/tests/support/hub_start.rs:127:        let wchan = match fs::read_to_string(format!("/proc/{pid}/task/{tid}/wchan")) {
crates/main/tests/support/hub_start.rs:131:        let stack = match fs::read_to_string(format!("/proc/{pid}/task/{tid}/stack")) {
crates/main/tests/support/journey.rs:456:    let mut ids: Vec<String> = fs::read_dir(log::sessions_dir(
crates/main/tests/support/mod.rs:850:        let Ok(entries) = fs::read_dir(&dir) else {
crates/main/tests/support/mod.rs:1384:    fs::read_dir("/proc")
crates/main/tests/support/mod.rs:1389:            fs::read_to_string(format!("/proc/{pid}/stat"))
crates/main/tests/support/mod.rs:1505:    let Ok(entries) = fs::read_dir(sessions) else {
crates/main/tests/support/mod.rs:2570:        Command::new("ps")
crates/main/tests/support/mod.rs:2800:        for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/support/package.rs:23:    for entry in fs::read_dir(from.join("providers")).unwrap() {
crates/main/tests/support/pty.rs:1763:        list_processes(deadline.left())
crates/main/tests/support/pty.rs:1840:pub(crate) fn list_processes(within: Duration) -> String {
crates/main/tests/support/pty.rs:1842:    let mut command = Command::new("ps");
crates/main/tests/timings/alloc_stats.rs:151:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/hub_timing.rs:148:    let path = fs::read_dir(setup.home().join("projects"))
crates/main/tests/timings/hub_timing.rs:412:        for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/jobs_timing.rs:105:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/jobs_timing.rs:120:    let log = fs::read_dir(&projects)
crates/main/tests/timings/log_search_timing.rs:69:    let log = fs::read_dir(&projects)
crates/main/tests/timings/log_search_timing.rs:109:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/log_search_timing.rs:331:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/log_search_timing.rs:347:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/loop_timing.rs:48:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/mcp_timing.rs:186:    let mut files: Vec<PathBuf> = fs::read_dir(&logs)
crates/main/tests/timings/picture_timing.rs:69:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/picture_timing.rs:452:    let stored: Vec<PathBuf> = fs::read_dir(session.join("artifacts"))
crates/main/tests/timings/picture_timing.rs:490:    let stored: Vec<PathBuf> = fs::read_dir(session.join("artifacts"))
crates/main/tests/timings/picture_timing.rs:561:        fs::read_dir(session.join("artifacts"))
crates/main/tests/timings/startup_timing.rs:48:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/startup_timing.rs:86:    let mut entries: Vec<_> = fs::read_dir(&logs).unwrap().map(|e| e.unwrap()).collect();
crates/main/tests/timings/tool_timing.rs:151:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/timings/tool_timing.rs:567:        let log = fs::read_dir(projects)
crates/main/tests/timings/worktree_timing.rs:90:    let mut entries: Vec<_> = fs::read_dir(&logs).unwrap().map(|e| e.unwrap()).collect();
crates/main/tests/tool_calls/approve.rs:71:        let mut names: Vec<String> = fs::read_dir(dir)
crates/main/tests/tool_calls/driver_shell_sent.rs:394:    let mut entries: Vec<String> = fs::read_dir(dir.join("artifacts"))
crates/main/tests/tool_calls/driver_shell_spill.rs:187:    let mut entries: Vec<String> = fs::read_dir(dir.join("artifacts"))
crates/main/tests/tool_calls/mcp_login.rs:671:    for entry in fs::read_dir(setup.home().join("logs")).unwrap() {
crates/main/tests/tool_calls/mcp_remote.rs:507:        let path = fs::read_dir(setup.home().join("credentials/mcp"))
crates/main/tests/tool_calls/mcp_remote.rs:890:    let mut files: Vec<_> = fs::read_dir(&logs)
crates/main/tests/tool_calls/mcp_view.rs:1260:    let entries = match fs::read_dir(path) {
crates/main/tests/tool_calls/mcp_view.rs:1326:    let mut command = std::process::Command::new("ps");
crates/main/tests/tool_calls/result_caps.rs:456:        !artifacts.is_dir() || fs::read_dir(&artifacts).unwrap().next().is_none(),
crates/main/tests/tool_calls/sandbox.rs:2193:                for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/tool_calls/sandbox.rs:2932:            for entry in fs::read_dir(&dir).unwrap() {
crates/main/tests/tool_calls/tools.rs:360:    for entry in fs::read_dir(&logs).unwrap() {
crates/main/tests/tool_calls/tools.rs:653:            for entry in fs::read_dir(&path).unwrap() {
crates/main/tests/tool_calls/tools.rs:1899:    let images = fs::read_dir(run.tools_session_dir(&setup).join("artifacts"))
crates/main/tests/tool_calls/tools.rs:3683:            &json!({"command": "cat /proc/self/environ"}),
crates/main/tests/tool_calls/tools.rs:3948:         comm=$(cat /proc/$pid/comm 2>/dev/null) || exit 1\n\
crates/main/tests/tool_calls/tools.rs:3951:         pid=$(sed 's/.*) //' /proc/$pid/stat | cut -d' ' -f2)\n\
crates/main/tests/tool_calls/tools.rs:3952:         done\ngrep VmHWM /proc/$pid/status\n",
crates/main/tests/tool_calls/tools.rs:4008:        let session = fs::read_dir(sessions)
crates/main/tests/tool_calls/tools.rs:4578:    let logs: Vec<PathBuf> = fs::read_dir(setup.home().join("detached"))
crates/main/tests/tool_calls/watchers.rs:119:    let ids: Vec<String> = match fs::read_dir(&dir) {
crates/mcp/src/cache_tests.rs:278:    let left: Vec<_> = std::fs::read_dir(&cache)
crates/support/src/atomic_tests.rs:23:    let mut names: Vec<String> = fs::read_dir(dir)
crates/support/src/git_tests.rs:1053:    let caller = Command::new("ps")
crates/support/src/group.rs:97:        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
crates/support/src/group_tests.rs:130:        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
crates/support/src/peer.rs:328:    std::path::PathBuf::from(format!("/proc/{}/{file}", pid.0))
crates/support/src/peer.rs:336:/// The second value of the `Uid:` line of `/proc/<pid>/status`: the
crates/support/src/peer.rs:364:/// The parent pid after the last `)` of `/proc/<pid>/stat`: the command
crates/support/src/peer.rs:382:/// The NUL-separated words of `/proc/<pid>/cmdline`: one trailing NUL ends
crates/support/src/peer_tests.rs:1032:fn ps_identities(deadline: Deadline) -> Vec<(Pid, Pid, EffectiveUid, u32)> {
crates/support/src/peer_tests.rs:1034:        std::process::Command::new("ps")
crates/support/src/peer_tests.rs:1057:fn ps_lists(deadline: Deadline, pid: Pid) -> bool {
crates/support/src/peer_tests.rs:1058:    ps_identities(deadline)
crates/support/src/peer_tests.rs:1074:    let mut candidates: Vec<(Pid, Pid, EffectiveUid, u32)> = ps_identities(deadline)
crates/support/src/peer_tests.rs:1087:            Err(_) if !ps_lists(deadline, pid) => continue,
crates/support/src/peer_tests.rs:1094:            Err(_) if !ps_lists(deadline, pid) => continue,
crates/tools/src/edit_tests.rs:49:    for entry in fs::read_dir(dir).unwrap() {
crates/tools/src/files/land_tests.rs:19:    for entry in fs::read_dir(dir).unwrap() {
crates/tools/src/image_tests.rs:431:    let alive = std::process::Command::new("ps")
crates/tools/src/image_tests.rs:711:    let alive = std::process::Command::new("ps")
crates/tools/src/image_tests.rs:750:    let alive = std::process::Command::new("ps")
crates/tools/src/job_timing_tests.rs:346:            let live = fakes::matching(marker, fakes::MUST_SUCCEED_WITHIN / 2).unwrap_or_default();
crates/tools/src/pdf_tests.rs:525:    let raws: Vec<_> = fs::read_dir(&artifacts)
crates/tools/src/pdf_tests.rs:552:        let left: Vec<_> = fs::read_dir(failing.path().join("artifacts"))
crates/tools/src/pdf_tests.rs:629:        let left: Vec<_> = fs::read_dir(dir.path().join("artifacts"))
crates/tools/src/read.rs:274:    let entries = match std::fs::read_dir(dir) {
crates/tools/src/read_tests.rs:450:    for entry in fs::read_dir(dir.path()).unwrap() {
crates/tools/src/shell/classify.rs:1135:/// under `/proc/` is not read-only.
crates/tools/src/shell/classify.rs:1157:/// it, where `/proc/<pid>/environ` holds every variable a process was given.
crates/tools/src/shell/classify_tests.rs:196:    assert_closed("cat </proc/version");
crates/tools/src/shell/classify_tests.rs:699:        "nl /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:700:        "nl notes.txt /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:998:        "sed -n 1p /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1442:    // `/proc/<pid>/environ` holds every variable the process was given,
crates/tools/src/shell/classify_tests.rs:1445:        "cat /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1446:        "head -c 100000 /proc/1/environ",
crates/tools/src/shell/classify_tests.rs:1449:        "cat ../../proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1450:        "cat /work/../proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1452:        "cat notes.txt /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1453:        "ls && cat /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1819:        "jq . /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1820:        "jq . /proc/../proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1821:        "jq . notes.txt /proc/self/environ",
crates/tools/src/shell/classify_tests.rs:1947:    for command in ["cd /proc", "cd /proc/self", "cd /proc/1/fd"] {
crates/tools/src/shell/classify_tests.rs:2072:        noted("cat /proc/version && ls"),
crates/tools/src/shell/classify_tests.rs:2073:        Some("Not shown read-only: `cat /proc/version`".to_owned())
crates/tools/src/shell/command_tests.rs:1659:    assert!(std::fs::read_dir(&artifacts).unwrap().next().is_none());
crates/tools/src/shell/command_tests.rs:2669:    for project in std::fs::read_dir(home.join("projects")).expect("projects lists") {
crates/tools/src/shell/detached_tests.rs:985:    let log_path = std::fs::read_dir(dir.path())
crates/tools/src/shell/entry.rs:268:/// environment into the result: the same leak the `/proc/` rule blocks.
crates/tools/src/shell/keeper_lock_tests.rs:1010:        .arg(format!("test ! -e /proc/self/fd/{fd}"))
crates/tools/src/shell/output_tests.rs:867:        std::fs::read_dir(artifacts.path())
crates/tools/src/shell/output_tests.rs:885:        std::fs::read_dir(artifacts.path())
crates/tools/src/shell/output_tests.rs:905:    let entries: Vec<_> = std::fs::read_dir(artifacts.path()).unwrap().collect();
crates/tools/src/shell/output_tests.rs:931:    let entries: Vec<_> = std::fs::read_dir(artifacts.path()).unwrap().collect();
crates/tools/src/shell/sandbox/mod.rs:1239:        let entries = std::fs::read_dir(&ancestor).map_err(|source| SetupError::List {
crates/tools/src/shell/sandbox/protected/baseline.rs:500:        let listing = match std::fs::read_dir(&directory) {
crates/tools/src/shell/sandbox/protected/baseline.rs:798:        let entries = std::fs::read_dir(path)
crates/tools/src/shell/sandbox/protected/restore.rs:193:    for entry in std::fs::read_dir(dir).map_err(|source| source.to_string())? {
crates/tools/src/shell/sandbox/sandbox_tests.rs:2241:    for project in std::fs::read_dir(&projects).expect("projects lists") {
crates/tools/src/shell/sandbox/sandbox_tests.rs:3198:    if let Ok(entries) = std::fs::read_dir(&projects) {
crates/tools/src/shell/sandbox/sandbox_tests.rs:3922:        for project in std::fs::read_dir(home.join("projects")).expect("projects lists") {
crates/tools/src/shell/sandbox/sandbox_tests.rs:4136:        for project in std::fs::read_dir(home.join("projects")).expect("projects list") {
crates/tools/src/shell/sandbox/sandbox_tests.rs:4559:        if std::fs::read_dir(&fiber).is_err() {
crates/tools/src/shell/spill_tests.rs:253:    let before: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
crates/tools/src/shell/spill_tests.rs:269:    let after: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
crates/tools/src/shell/spill_tests.rs:317:        std::fs::read_dir(&bad).unwrap().next().is_none(),
crates/tools/src/shell/spill_tests.rs:372:        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
crates/tools/src/shell/spill_tests.rs:428:        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
crates/tools/src/shell_tests.rs:1612:        std::fs::read_dir(dir.path().join("artifacts"))
crates/tools/src/shell_tests.rs:2596:    let logs: Vec<_> = std::fs::read_dir(dir.path().join("detached"))
crates/tools/src/shell_tests.rs:2681:        let Ok(entries) = std::fs::read_dir(&dir) else {
crates/tools/src/web_fetch_tests.rs:400:    fs::read_dir(rig.artifacts()).map_or(true, |mut entries| entries.next().is_none())
crates/tools/src/web_fetch_tests.rs:1971:    let saved: Vec<_> = fs::read_dir(rig.artifacts())
crates/tools/src/web_fetch_tests.rs:2201:        assert_eq!(fs::read_dir(rig.artifacts()).unwrap().count(), 1);
crates/tools/src/web_fetch_tests.rs:2220:        assert_eq!(fs::read_dir(rig.artifacts()).unwrap().count(), 1);
crates/tools/tests/shell.rs:1912:    let files: Vec<_> = std::fs::read_dir(&exited.artifacts)
crates/tools/tests/shell.rs:3199:    assert!(std::fs::read_dir(&artifacts).unwrap().next().is_none());
crates/tools/tests/shell.rs:3218:    let entries: Vec<_> = std::fs::read_dir(&artifacts).unwrap().collect();
crates/tui/src/editor_tests.rs:164:    std::fs::read_dir(dir)
crates/tui/src/event_loop_tests.rs:1752:        let left = fakes::matching(&self.script, fakes::MUST_SUCCEED_WITHIN / 2)
crates/tui/src/files.rs:272:    let read = match std::fs::read_dir(base) {
crates/tui/src/settings_view/paths_and_origins.rs:41:    let mut children: Vec<PathBuf> = std::fs::read_dir(&current)
crates/tui/src/theme_tests.rs:283:    for entry in std::fs::read_dir(dir).unwrap_or_else(|err| panic!("{}: {err}", dir.display())) {
crates/tui/src/viewer_tests.rs:152:    let left: Vec<String> = std::fs::read_dir(dir.path())
crates/tui/src/viewer_tests.rs:201:    let left: Vec<String> = std::fs::read_dir(dir.path())
crates/tui/src/viewer_tests.rs:229:    let left: Vec<String> = std::fs::read_dir(&parent)
crates/worktree/src/create_tests.rs:246:            assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
```

## Verdict table

There is one row for every command result. Hand-added rows appear after the command results and say why the anchors missed them.

| file:line | verdict | error handling | follow-up or coverage |
| --- | --- | --- | --- |
| `crates/cli/src/approve_tests.rs:64` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/approve_tests.rs:68` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/approve_tests.rs:423` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/config_extension_tests.rs:469` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/doctor/doctor_tests.rs:188` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/extension/approve.rs:150` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/cli/src/extension_repo_tests.rs:129` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/extension_repo_tests.rs:212` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/extension_test.rs:180` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/cli/src/extension_tests.rs:535` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/extension_test_tests.rs:468` | out | The exit loop retries on a live pid, but `pid_is_zombie` retries only the expected `NotFound`; every other process-read error panics. | — |
| `crates/cli/src/extension_test_tests.rs:486` | out | `pid_is_zombie` returns `false` only for the expected mid-exit `NotFound`; every other `/proc` or `ps` error panics. | — |
| `crates/cli/src/extension_test_tests.rs:487` | out | The Linux read maps expected `NotFound` to not-yet and panics on every other error; it does not silently discard listing failures. | — |
| `crates/cli/src/extension_test_tests.rs:493` | out | The Linux helper panics with the read error for every case except the explicitly handled `NotFound` race. | — |
| `crates/cli/src/extension_test_tests.rs:498` | out | The macOS helper checks `ps` success and panics on nonzero status or spawn error; no listing failure becomes retry-false. | — |
| `crates/cli/src/extension_test_tests.rs:499` | out | The `ps` call is matched explicitly; nonzero status and spawn errors panic in the polling helper. | — |
| `crates/cli/src/extension_test_tests.rs:560` | out | This test catches and checks the helper panic; it does not turn a process error into a retry result. | — |
| `crates/cli/src/feedback.rs:343` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/cli/src/feedback_tests.rs:413` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/feedback_tests.rs:437` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/feedback_tests.rs:456` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/hub_service_tests.rs:931` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/hub_status.rs:235` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/cli/src/login/browser_tests.rs:150` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/mcp_add_tests.rs:236` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/models_tests.rs:28` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/prune/ignored.rs:130` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/cli/src/prune/sessions_tests.rs:545` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/prune/worktrees.rs:168` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/cli/src/prune/worktrees.rs:473` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/cli/src/update_tests.rs:321` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/update_tests.rs:357` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/cli/src/update_tests.rs:405` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/update_tests.rs:411` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/cli/src/update_tests.rs:484` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/src/cache.rs:73` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/config/src/credential_file_tests.rs:102` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/src/credential_file_tests.rs:118` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/config/src/credential_file_tests.rs:156` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/config/src/credential_file_tests.rs:206` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/src/credential_file_tests.rs:217` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/src/credential_file_tests.rs:259` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/src/credential_origin.rs:310` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/config/src/extension.rs:651` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/config/src/import.rs:634` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/config/src/import.rs:1680` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/config/src/import.rs:1710` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/config/src/lib.rs:754` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/config/src/mcp_tokens_tests.rs:61` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/src/secret.rs:279` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/config/src/themes.rs:83` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/config/src/write_lock_tests.rs:104` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/config/src/write/notes_tests.rs:109` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/src/write.rs:802` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/config/tests/secrets.rs:76` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/config/tests/secrets.rs:110` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/config/tests/writes.rs:505` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/diag/src/diag/memory.rs:4` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/diag/src/diag/memory.rs:5` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/diag/src/diag/memory.rs:31` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/diag/src/diag/memory.rs:32` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/diag/src/diag/memory.rs:36` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/diag/src/diag/memory.rs:37` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/diag/src/diag/memory.rs:87` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/diag/src/diag/memory.rs:103` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/diag/src/diag.rs:734` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/diag/src/diag_tests.rs:296` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/doors/src/isolation_tests.rs:450` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/doors/src/notes.rs:200` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/doors/src/sessions.rs:34` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/doors/src/sessions.rs:253` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/doors/src/session_tests.rs:773` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/doors/src/signals_tests.rs:151` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/doors/tests/socket.rs:5097` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/doors/tests/socket.rs:6371` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/git_tests.rs:153` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/src/git_tests.rs:163` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/src/git_tests.rs:247` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/src/host/fs.rs:379` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/extensions/src/installed.rs:175` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/installed.rs:262` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/extensions/src/installed.rs:430` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/install.rs:304` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/extensions/src/install.rs:615` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/extensions/src/install_tests.rs:332` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/install_tests.rs:626` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/install_tests.rs:811` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/lua_provider.rs:449` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/extensions/src/manage.rs:92` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/extensions/src/providers/declared.rs:11` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/release.rs:79` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/extensions/src/release.rs:277` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/release.rs:422` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/extensions/src/release_tests.rs:163` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/release_tests.rs:338` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/release_tests.rs:358` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/release_tests.rs:605` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/release/unpack_tests.rs:41` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/release/unpack_tests.rs:48` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/repository/declared_tests.rs:615` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/src/repository/declared_tests.rs:625` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/src/repository/declared_tests.rs:735` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/src/repository/offer_tests.rs:247` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/repository/project.rs:335` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/repository/servers_tests.rs:282` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/repository/store_remove_tests.rs:313` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/repository/store_remove_tests.rs:336` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/repository/store_remove_tests.rs:348` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/repository/store.rs:335` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/repository/store.rs:355` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/repository/store.rs:376` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/repository/store.rs:821` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/repository/store_tests.rs:64` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/extensions/src/repository/store_tests.rs:78` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/extensions/src/repository/store_tests.rs:227` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/repository/store_tests.rs:279` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/repository/store_tests.rs:725` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/repository/store_tests.rs:742` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/update.rs:258` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/extensions/src/update_tests.rs:383` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/update_tests.rs:900` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/src/update_tests.rs:1121` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/src/update_tests.rs:1841` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/common/mod.rs:40` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/tests/common/mod.rs:112` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/tests/common/mod.rs:122` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/tests/common/mod.rs:759` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/common/mod.rs:808` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/git_install.rs:73` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/git_install.rs:1007` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/git_install.rs:1729` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/git_install.rs:2261` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/tests/host_script.rs:99` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/tests/install.rs:18` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/extensions/tests/install.rs:239` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/tests/models.rs:1234` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/tests/oauth.rs:1353` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/tests/pinned_copy.rs:334` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/extensions/tests/pinned_depends.rs:157` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/tests/release.rs:180` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/tests/release.rs:307` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/repository_load.rs:91` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/repository_load.rs:1239` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/extensions/tests/repository_load.rs:1924` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/extensions/tests/repository_load.rs:1954` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/fakes/src/children_tests.rs:169` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/fakes/src/hold_tests.rs:149` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/fakes/src/hold_tests.rs:332` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/fakes/src/hold_tests.rs:338` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/fakes/src/hold_tests.rs:405` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/fakes/src/hold_tests.rs:406` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/fakes/src/process_group.rs:291` | out | The process-list helper returns its `io::Result` to the caller; this line does not discard the listing error. | — |
| `crates/fakes/src/temp_dir.rs:247` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/fakes/src/temp_dir.rs:306` | out | This drop-time permission-restoration walk returns or skips on errors; it does not drive a retry predicate. | — |
| `crates/fakes/src/temp_dir.rs:390` | out | The `/proc` directory error propagates from `candidate_pids`, but the drop-time holder scan maps a failed scan to empty and returns, not retry-false. | — |
| `crates/fakes/src/temp_dir.rs:420` | out | An unreadable fd directory becomes `false`; holder cleanup treats that as no holder and returns, not as not-yet. | — |
| `crates/fakes/src/temp_dir.rs:616` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/fakes/src/temp_dir_tests.rs:59` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/fakes/src/temp_dir_tests.rs:159` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/fakes/tests/child_env_scan.rs:62` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/hub/src/connection_tests.rs:4267` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/hub/src/delete_tests.rs:715` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/hub/src/devices.rs:34` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/hub/src/devices.rs:197` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/hub/src/directories.rs:27` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/hub/src/directories_tests.rs:169` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/hub/src/fake.rs:617` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/hub/src/feed.rs:553` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/hub/src/pairing.rs:447` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/hub/src/sessions_stop.rs:353` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/jobs/src/delegate/message_resume_tests.rs:887` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/jobs/src/delegate/run_tests.rs:1426` | in | Spawn errors panic, but the `ps` exit status is unchecked; nonzero output looks absent and the loop retries. | [#5625](https://github.com/aakshintala/fiber/issues/5625) |
| `crates/jobs/src/registry_tests.rs:207` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/jobs/src/tool_tests.rs:2061` | out | `spawn_ps` returns a receiver carrying `io::Result<Output>`; the spawn/listing error remains available to the polling caller. | — |
| `crates/jobs/src/tool_tests.rs:2065` | out | The worker sends the `Command::output` result through its channel; it does not discard the spawn or listing error. | — |
| `crates/jobs/src/tool_tests.rs:2268` | in | `listing_settled` treats non-success and missed receive as not settled; the outer wait retries (spawn errors panic). | [PR #4985](https://github.com/aakshintala/fiber/pull/4985) |
| `crates/jobs/src/tool_tests.rs:2300` | in | `group_holds_original` treats failed, nonzero, or timed-out `ps` as a survivor; the outer wait retries. | [PR #4985](https://github.com/aakshintala/fiber/pull/4985) |
| `crates/jobs/src/tool_tests.rs:2331` | in | A failed or nonzero snapshot returns `None`; `fixture_group` treats that as not-yet and retries. | [PR #4985](https://github.com/aakshintala/fiber/pull/4985) |
| `crates/log/src/artifact_tests.rs:457` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/log/src/artifact_tests.rs:490` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/log/src/crash_tests.rs:291` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/log/src/crash_tests.rs:297` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/log/src/escalations/place.rs:28` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/log/src/escalations/place.rs:48` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/log/src/export.rs:64` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/log/src/export_tests.rs:123` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/log/src/export_tests.rs:225` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/log/src/name.rs:22` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/log/src/name.rs:67` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/log/src/read.rs:149` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/log/src/resolve.rs:26` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/log/src/resolve.rs:86` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/log/src/scan.rs:40` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/log/src/scan.rs:73` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/log/src/scan.rs:458` | out | Production implementation outside the test-predicate fence; it maps the read error to absence or a default. | — |
| `crates/log/src/search.rs:322` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/log/src/search/session.rs:117` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/log/src/search_tests.rs:535` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/log/tests/writing.rs:30` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:301` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/loop/src/hooks_tests.rs:810` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:1948` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:1979` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:2007` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:2067` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:2165` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:2277` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/hooks_tests.rs:2621` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/jobs_tests.rs:6128` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/jobs_tests.rs:6161` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/skills.rs:272` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/loop/src/skills.rs:360` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/loop/src/status_tests.rs:3349` | out | This `/proc` reference is a one-shot read or test fixture, not a retry predicate. | — |
| `crates/loop/src/status_tests.rs:3379` | out | This builds a process path or command string; it does not execute a listing predicate at this line. | — |
| `crates/loop/src/timing_tests.rs:1550` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/src/timing_tests.rs:1880` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/tests/reviewer_eval.rs:1715` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/tests/reviewer_eval.rs:1742` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/tests/rewind.rs:3187` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/tests/rewind.rs:3205` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/loop/tests/support/review.rs:1254` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/src/builtin_tests.rs:1852` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/main/src/case/run_tests.rs:26` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/src/configure/login_tests.rs:721` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/src/configure/remote_tests.rs:1495` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/src/mcp_servers/repository_servers_tests.rs:640` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/src/reload_tests.rs:484` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/src/reload_tests.rs:2012` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/src/reload_tests.rs:2054` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/src/test_support.rs:10` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/src/timing_tests.rs:169` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/src/timing_tests.rs:197` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/src/tui_extensions.rs:479` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/main/tests/commands/archive.rs:95` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/archive.rs:456` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/archive.rs:617` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/archive.rs:822` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/change_workspace.rs:91` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/change_workspace.rs:354` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/commands/change_workspace.rs:358` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/commands/change_workspace.rs:402` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/main/tests/commands/change_workspace.rs:769` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/change_workspace.rs:1417` | in | The projects-directory error skips the scan; `until_moved` finds nothing and retries. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/commands/change_workspace.rs:1420` | in | The sessions-directory error continues to the next project; the enclosing loop retries. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/commands/clear.rs:55` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/commands/clear.rs:175` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/commands/delete.rs:355` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/commands/diagnostics.rs:52` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/feedback.rs:407` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/import.rs:494` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/import.rs:519` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/install_script.rs:208` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/install_script.rs:226` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/install_script.rs:334` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/install_script.rs:998` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/name_session.rs:74` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/prune.rs:686` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/prune.rs:973` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/release_pack.rs:1005` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/setup.rs:119` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/commands/setup.rs:267` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/commands/slash_aliases.rs:281` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/startup_log.rs:56` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/update.rs:403` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/commands/update.rs:437` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/delegation/ask.rs:2672` | out | The error maps to `false`, but this is a one-shot assertion or state check, not a retry predicate. | — |
| `crates/main/tests/delegation/ask_worktree.rs:323` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/delegation/ask_worktree.rs:385` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/delegation/ask_worktree.rs:422` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/delegation/delegates.rs:4791` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/delegation/delegates.rs:5050` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/delegation/delegates.rs:7100` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/delegation/delegates.rs:7116` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/delegation/delegates.rs:7949` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/delegation/delegates.rs:8032` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/delegation/delegates.rs:11143` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/extension_host/extension_callback_shutdown.rs:364` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/extension_callback_shutdown.rs:381` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/main/tests/extension_host/extension_codemode.rs:425` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/extension_diagnostics.rs:187` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/extension_test.rs:59` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/extension_update_all.rs:147` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/hooks_offer.rs:75` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/extension_host/hooks.rs:680` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/hooks.rs:1831` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/process_extensions.rs:71` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/extension_host/process_extensions.rs:75` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/extension_host/process_extensions.rs:1074` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/process_extensions.rs:1080` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/repository_hooks.rs:451` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/repository_hooks.rs:453` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/repository_load.rs:217` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/repository_load.rs:327` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/repository_load.rs:332` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/repository_load.rs:497` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/repository_load.rs:499` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/repository_servers.rs:267` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/extension_host/skill.rs:610` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/extension_host/skill.rs:736` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/changed_files_remote.rs:427` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_environment.rs:111` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_exit_window.rs:128` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/hub_exit_window.rs:1113` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_exit_window.rs:1117` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_prune.rs:176` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/hub_daemon/hub_remote_terminal.rs:116` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/hub_remote_terminal.rs:122` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/hub_remote_terminal.rs:552` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_remote_terminal.rs:657` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_resume.rs:130` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub.rs:97` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub.rs:106` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_start_overrides.rs:38` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_start_overrides.rs:194` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/hub_start_overrides.rs:203` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/hub_start_worktree.rs:248` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/hub_status.rs:57` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/keeper.rs:276` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/keeper.rs:1280` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/main/tests/hub_daemon/keeper.rs:1430` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/keeper.rs:1469` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/keeper.rs:1903` | out | An unreadable fd directory or entry becomes no match; callers assert once, so this is not a retry predicate. | — |
| `crates/main/tests/hub_daemon/keeper.rs:2612` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/keeper.rs:3843` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/keeper.rs:3849` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/keeper.rs:3940` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/keeper_version.rs:215` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/shutdown.rs:115` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/shutdown.rs:138` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/hub_daemon/shutdown.rs:381` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/socket.rs:560` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/hub_daemon/support_helpers.rs:1132` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/main/tests/hub_daemon/support_helpers.rs:1141` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/hub_daemon/support_helpers.rs:1324` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/main/tests/hub_daemon/support_helpers.rs:1347` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/main/tests/main_journeys/delegate_steering.rs:49` | in | `read_dir` error returns `false`; `wait_until` treats that as not-yet and retries. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/main_journeys.rs:1826` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/main_journeys.rs:3211` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/providers/credential_signals.rs:315` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/main/tests/providers/credential_signals.rs:729` | out | The helper propagates the listing error with `map_err` or `?`; no retry-false is produced. | — |
| `crates/main/tests/providers/credential_timeout.rs:66` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/providers/databricks.rs:828` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/providers/live_codex.rs:41` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/providers/login.rs:284` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/providers/login.rs:1232` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/providers/model_picker_keys.rs:269` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/providers/model_picker_keys.rs:722` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/providers/model_picker_name.rs:29` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/providers/models.rs:696` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/main/tests/providers/model_switch.rs:1787` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/providers/provider_diagnostics.rs:56` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screen_looks/item_views_look.rs:173` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/main/tests/screen_looks/item_views_look.rs:234` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/screen_looks/look.rs:776` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/main/tests/screen_looks/look.rs:793` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/main/tests/screen_looks/rail_look.rs:243` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/screen_looks/search_look.rs:1051` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/screen_looks/search_look.rs:1088` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/screen_looks/search_look.rs:1113` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/screen_looks/shell_look.rs:312` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/screen_looks/shell_look.rs:314` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/screen_looks/swapped_panels_look.rs:1273` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screens/ask_user_form.rs:868` | out | The listing result is unwrapped, so an error panics instead of becoming a retry result. | — |
| `crates/main/tests/screens/inline_images.rs:186` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screens/inline_images.rs:651` | out | The enclosing match handles listing errors explicitly; it does not return an error as not-yet. | — |
| `crates/main/tests/screens/journeys.rs:497` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/screens/journeys.rs:530` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/main/tests/screens/pty_sync_output.rs:535` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screens/steer_drawn.rs:97` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/screens/terminal_overrides.rs:77` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screens/terminal.rs:125` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screens/terminal.rs:993` | in | The sessions-directory error leaves `found` empty; `stored_pixel` retries until its deadline. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/screens/terminal.rs:995` | in | The artifacts-directory error skips those files; `stored_pixel` retries until its deadline. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/screens/terminal.rs:2562` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screens/terminal.rs:2703` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/screens/terminal.rs:2726` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/screens/terminal.rs:3751` | in | `is_ok_and` maps the listing error to `false`; `wait_until` retries the session-count check. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/screens/tui_context_after_cd.rs:36` | in | The projects-directory error leaves no keys; `until_moved` retries without a match. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/screens/tui_context_after_cd.rs:39` | in | The sessions-directory error skips that project; `until_moved` retries without a match. | [#5624](https://github.com/aakshintala/fiber/issues/5624) |
| `crates/main/tests/screens/workspace_picker.rs:32` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/screens/workspace_picker.rs:38` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/session_turns/reload.rs:890` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/session_turns/rewind.rs:86` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/session_turns/rewind.rs:830` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/session_turns/rewind.rs:846` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/session_turns/session_command.rs:1393` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/session_turns/session_search.rs:172` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/session_turns/sessions_search.rs:350` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/support/hub_start.rs:93` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/main/tests/support/hub_start.rs:98` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/main/tests/support/hub_start.rs:103` | out | A missing `/proc` task directory is rendered as diagnostic text; this helper does not return a retry predicate. | — |
| `crates/main/tests/support/hub_start.rs:114` | out | A failed stat read becomes a diagnostic zombie flag; this report helper is not polled. | — |
| `crates/main/tests/support/hub_start.rs:127` | out | A failed `wchan` read becomes diagnostic text; no retry predicate receives it. | — |
| `crates/main/tests/support/hub_start.rs:131` | out | A failed stack read becomes diagnostic text; no retry predicate receives it. | — |
| `crates/main/tests/support/journey.rs:456` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/support/mod.rs:850` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/support/mod.rs:1384` | out | Opening `/proc` panics on error; later iterator-item errors are dropped, and the helper is not a not-yet retry predicate. | — |
| `crates/main/tests/support/mod.rs:1389` | out | A process-stat read error becomes `false`; the only waiting caller negates this result, so the error settles rather than retries. | — |
| `crates/main/tests/support/mod.rs:1505` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/main/tests/support/mod.rs:2570` | out | This is a panic diagnostic: output errors become diagnostic text and are never returned as a retry predicate. | — |
| `crates/main/tests/support/mod.rs:2800` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/support/package.rs:23` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/support/pty.rs:1763` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/main/tests/support/pty.rs:1840` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/main/tests/support/pty.rs:1842` | out | The bounded helper expects spawn success and asserts `status.success()`; listing failure panics before any predicate result. | — |
| `crates/main/tests/timings/alloc_stats.rs:151` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/hub_timing.rs:148` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/hub_timing.rs:412` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/jobs_timing.rs:105` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/jobs_timing.rs:120` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/log_search_timing.rs:69` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/log_search_timing.rs:109` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/log_search_timing.rs:331` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/log_search_timing.rs:347` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/loop_timing.rs:48` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/mcp_timing.rs:186` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/picture_timing.rs:69` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/picture_timing.rs:452` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/picture_timing.rs:490` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/picture_timing.rs:561` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/startup_timing.rs:48` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/startup_timing.rs:86` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/tool_timing.rs:151` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/timings/tool_timing.rs:567` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/timings/worktree_timing.rs:90` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/tool_calls/approve.rs:71` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/tool_calls/driver_shell_sent.rs:394` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/tool_calls/driver_shell_spill.rs:187` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/tool_calls/mcp_login.rs:671` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/tool_calls/mcp_remote.rs:507` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/tool_calls/mcp_remote.rs:890` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/main/tests/tool_calls/mcp_view.rs:1260` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/main/tests/tool_calls/mcp_view.rs:1326` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/main/tests/tool_calls/result_caps.rs:456` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/tool_calls/sandbox.rs:2193` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/tool_calls/sandbox.rs:2932` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/main/tests/tool_calls/tools.rs:360` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:653` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:1899` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:3683` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:3948` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:3951` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:3952` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:4008` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/tools.rs:4578` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/main/tests/tool_calls/watchers.rs:119` | out | The one-shot caller handles the listing error in its `Err` arm; it does not feed that result to a retry predicate. | — |
| `crates/mcp/src/cache_tests.rs:278` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/support/src/atomic_tests.rs:23` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/support/src/git_tests.rs:1053` | out | This process query is checked or used once; its error does not become a retry result. | — |
| `crates/support/src/group.rs:97` | out | The support helper maps a `/proc` read or parse error to `None`; it is not itself a poll, so its two retrying test callers are hand-added below. | — |
| `crates/support/src/group_tests.rs:130` | out | The process-file read fails loudly on error; it does not turn an error into retry-false. | — |
| `crates/support/src/peer.rs:328` | out | This constructs a `/proc` path; it performs no read and discards no process error. | — |
| `crates/support/src/peer.rs:336` | out | This documents a `/proc` field; no read or poll occurs on this line. | — |
| `crates/support/src/peer.rs:364` | out | This documents a `/proc` field; no read or poll occurs on this line. | — |
| `crates/support/src/peer.rs:382` | out | This documents a `/proc` field; no read or poll occurs on this line. | — |
| `crates/support/src/peer_tests.rs:1032` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/support/src/peer_tests.rs:1034` | out | `ps` spawn and status failures panic before the one-shot oracle returns; no wait predicate receives `false`. | — |
| `crates/support/src/peer_tests.rs:1057` | out | This process-list helper is checked or used once; it does not discard a listing error into a retry result. | — |
| `crates/support/src/peer_tests.rs:1058` | out | `ps_lists` performs one checked snapshot through `ps_identities`; listing errors panic instead of becoming retry-false. | — |
| `crates/support/src/peer_tests.rs:1074` | out | The checked `ps` snapshot is a one-shot oracle for candidate selection, not a retry predicate. | — |
| `crates/support/src/peer_tests.rs:1087` | out | A failed kernel read retries only when a fresh checked `ps` snapshot proves the pid vanished; listing errors panic. | — |
| `crates/support/src/peer_tests.rs:1094` | out | A failed kernel read retries only when a fresh checked `ps` snapshot proves the pid vanished; listing errors panic. | — |
| `crates/tools/src/edit_tests.rs:49` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/files/land_tests.rs:19` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/image_tests.rs:431` | out | This one-shot assertion maps nonzero `ps` status to `false` and asserts the child is gone; it does not retry. | — |
| `crates/tools/src/image_tests.rs:711` | out | This one-shot process check unwraps spawn, then uses status as an assertion value; it is not a retry predicate. | — |
| `crates/tools/src/image_tests.rs:750` | out | This one-shot process check unwraps spawn, then uses status as an assertion value; it is not a retry predicate. | — |
| `crates/tools/src/job_timing_tests.rs:346` | out | The listing is only a timeout diagnostic; an error becomes an empty diagnostic before the helper panics, not a retry result. | — |
| `crates/tools/src/pdf_tests.rs:525` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/pdf_tests.rs:552` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/pdf_tests.rs:629` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/read.rs:274` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/tools/src/read_tests.rs:450` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/classify.rs:1135` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/tools/src/shell/classify.rs:1157` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/tools/src/shell/classify_tests.rs:196` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:699` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:700` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:998` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1442` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/tools/src/shell/classify_tests.rs:1445` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1446` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1449` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1450` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1452` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1453` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1819` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1820` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1821` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:1947` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:2072` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/classify_tests.rs:2073` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/command_tests.rs:1659` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/command_tests.rs:2669` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/detached_tests.rs:985` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/shell/entry.rs:268` | out | Comment or documentation only; this match does not evaluate a poll or discard a runtime error. | — |
| `crates/tools/src/shell/keeper_lock_tests.rs:1010` | out | The `/proc` text is shell input or a parser fixture; Fiber does not run a Rust listing predicate here. | — |
| `crates/tools/src/shell/output_tests.rs:867` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/shell/output_tests.rs:885` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/shell/output_tests.rs:905` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/output_tests.rs:931` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/sandbox/mod.rs:1239` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/tools/src/shell/sandbox/protected/baseline.rs:500` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/tools/src/shell/sandbox/protected/baseline.rs:798` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/tools/src/shell/sandbox/protected/restore.rs:193` | out | Production implementation outside the test-predicate fence; it propagates or returns the listing error. | — |
| `crates/tools/src/shell/sandbox/sandbox_tests.rs:2241` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/sandbox/sandbox_tests.rs:3198` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/tools/src/shell/sandbox/sandbox_tests.rs:3922` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/sandbox/sandbox_tests.rs:4136` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/sandbox/sandbox_tests.rs:4559` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/shell/spill_tests.rs:253` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/spill_tests.rs:269` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/spill_tests.rs:317` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/spill_tests.rs:372` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell/spill_tests.rs:428` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/shell_tests.rs:1612` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/shell_tests.rs:2596` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/shell_tests.rs:2681` | out | The helper maps a listing error to empty or skips it; its caller uses the scan once, not as a retry predicate. | — |
| `crates/tools/src/web_fetch_tests.rs:400` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/web_fetch_tests.rs:1971` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/src/web_fetch_tests.rs:2201` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/src/web_fetch_tests.rs:2220` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/tests/shell.rs:1912` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tools/tests/shell.rs:3199` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tools/tests/shell.rs:3218` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tui/src/editor_tests.rs:164` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tui/src/event_loop_tests.rs:1752` | out | The listing `Result` remains available to the one-shot assertion or diagnostic; no retry predicate drops it. | — |
| `crates/tui/src/files.rs:272` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/tui/src/settings_view/paths_and_origins.rs:41` | out | Production implementation outside the test-predicate fence; this line is not a test poll predicate. | — |
| `crates/tui/src/theme_tests.rs:283` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/tui/src/viewer_tests.rs:152` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tui/src/viewer_tests.rs:201` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/tui/src/viewer_tests.rs:229` | out | This is a one-shot listing or fixture check; any error is handled at the caller, not returned as retry-false. | — |
| `crates/worktree/src/create_tests.rs:246` | out | This one-shot fixture or state scan unwraps the listing, so an error fails instead of becoming retry-false. | — |
| `crates/jobs/src/tool_tests.rs:2318` (hand-added) | in | Hand-added: `support::group::start_time` is not an anchor; unreadable start time becomes `None`, and `member_counts_as_survivor` conservatively keeps the wait alive. | [PR #4985](https://github.com/aakshintala/fiber/pull/4985) |
| `crates/jobs/src/tool_tests.rs:2352` (hand-added) | in | Hand-added: `support::group::start_time` is not an anchor; unreadable start time returns `None`, and the fixture loop retries until its deadline. | [PR #4985](https://github.com/aakshintala/fiber/pull/4985) |
| `crates/main/tests/hub_daemon/stop_cross_version.rs:322` (hand-added) | out | Hand-added: the command finds the `/proc` helper, not this caller; a stat-read error becomes `false`, then `!` settles the wait instead of retrying. | — |
| `crates/worktree/src/create_tests.rs:894` (hand-added) | out | Hand-added per the ruling: `receive_bounded` polls a channel; timeout retries and disconnect panics, with no listing or process call. | — |
| `crates/tools/src/image_tests.rs:917` (hand-added) | out | Hand-added per the ruling: `advance_polls_or_result` polls a result channel; disconnect panics and no listing or process call occurs. | — |

The table has 539 rows: 14 `in` and 525 `out`. The class count is **14** `in` rows.

## Follow-up coverage

PR #4985 already covers five `in` rows in `crates/jobs/src/tool_tests.rs`: the three `ps` snapshots and the two hand-added `support::group::start_time` consumers. Its settle logic treats failed listings and unreadable start times conservatively, so they keep the wait alive. See [PR #4985](https://github.com/aakshintala/fiber/pull/4985).

The other nine `in` rows now have follow-up tickets: [#5624](https://github.com/aakshintala/fiber/issues/5624) covers directory-listing waits and [#5625](https://github.com/aakshintala/fiber/issues/5625) covers the sleeper process listing. No site was fixed in this audit.

### Follow-up A: directory-listing waits ([#5624](https://github.com/aakshintala/fiber/issues/5624))

Ticket title: Propagate unexpected directory-listing errors from test waits

Affected rows: `delegate_session` at `crates/main/tests/main_journeys/delegate_steering.rs:49`; `until_moved` at `crates/main/tests/commands/change_workspace.rs:1417,1420`; `until_moved` at `crates/main/tests/screens/tui_context_after_cd.rs:36,39`; `stored_pixel` at `crates/main/tests/screens/terminal.rs:993,995`; and the second-session wait at `crates/main/tests/screens/terminal.rs:3751`.

Acceptance: keep each success condition and deadline. Preserve directory absence only where it is a documented not-yet state. Make other `read_dir` and iterator-entry errors fail with the path and source instead of looking like no match. Add focused evidence that an unexpected listing error fails instead of retrying.

Filed with labels `test-only` and `ready-for-agent`.

### Follow-up B: sleeper process listing ([#5625](https://github.com/aakshintala/fiber/issues/5625))

Ticket title: Fail the sleeper wait when ps exits unsuccessfully

Affected row: `crates/jobs/src/delegate/run_tests.rs:1426` in `wait_sleeper`.

Acceptance: check the `ps` exit status before interpreting stdout and report a non-success result. Add focused evidence that a spawned `ps` exiting nonzero fails the wait instead of looking like an absent sleeper. Keep the success condition and deadline.

Filed with labels `test-only` and `ready-for-agent`.

## Audit boundaries

The sites fixed by #4201 are out at this base because unexpected listing errors now panic or propagate; only the documented `NotFound` not-yet case remains false. The `group_has_live_members` caller is hand-added as out: its ignored process-stat error becomes `true` after negation, so the wait settles rather than retries. `receive_bounded` and `advance_polls_or_result` are hand-added per the surveyor ruling; they poll channels and do not discard listing/process errors.

No production code or candidate site changed. `scripts/check --rules-by-path` passed; it selected the docs check and no Rust tests.
