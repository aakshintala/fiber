use std::fs;
use std::io::Read;
use std::time::Duration;

use fakes::TempDir;
use serde_json::{Value, json};

use super::{
    DRIP_BYTES, Home, config, drip_down, provider_base_url, read_logs, upstream_addr, write_config,
};

#[test]
fn a_new_home_seeds_a_fresh_catalog_cache() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let home = Home::new(&exe).expect("a home copies the test binary");
    let cache = home.home().join("cache/models.dev/api.json");
    let value: Value =
        serde_json::from_slice(&fs::read(&cache).expect("the models.dev cache exists"))
            .expect("the models.dev cache is JSON");
    assert!(value.is_object(), "the catalogue is an object: {value}");
    let modified = fs::metadata(&cache)
        .expect("the cache metadata exists")
        .modified()
        .expect("the cache has a modification time");
    let refresh_after = Duration::from_secs(24 * 60 * 60);
    assert!(
        !extensions::models_dev::should_fetch(
            &home.home(),
            true,
            Some(refresh_after),
            modified + Duration::from_secs(60 * 60),
        ),
        "a one-hour-old catalogue does not need a fetch"
    );
    assert!(
        extensions::models_dev::should_fetch(
            &home.home(),
            true,
            Some(refresh_after),
            modified + Duration::from_secs(25 * 60 * 60),
        ),
        "a 25-hour-old catalogue needs a fetch"
    );
}

#[test]
fn a_new_home_copies_a_colocated_keeper_binary() {
    let source = TempDir::new("binary-pair");
    let fiber = source.path().join("fiber");
    let keeper = source.path().join("fiber-keeper");
    fs::write(&fiber, b"fiber").unwrap();
    fs::write(&keeper, b"keeper").unwrap();

    let home = Home::new(&fiber).expect("a home copies the binary pair");

    assert_eq!(fs::read(home.fiber()).unwrap(), b"fiber");
    assert_eq!(
        fs::read(home.root().join("fiber-keeper")).unwrap(),
        b"keeper"
    );
}

#[test]
fn config_without_diagnostics_is_the_default_install() {
    assert_eq!(
        config(false, None),
        json!({
            "model": "fake/m",
            "session": {"idle_exit_ms": 3600000},
            "hub": {"idle_exit_ms": 1000}
        })
    );
}

#[test]
fn listing_config_writer_keeps_all_exited_sessions_without_starting_a_home() {
    let dir = TempDir::new("config");
    let path = dir.path().join("config.json");
    write_config(&path, false, Some(0)).expect("the config is written");
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(path).expect("the config exists"))
            .expect("the config is JSON");
    assert_eq!(value["session"]["keep_exited"], 0);
}

#[test]
fn config_writer_propagates_write_failures() {
    let dir = TempDir::new("config");
    let parent = dir.path().join("not-a-directory");
    fs::write(&parent, "file").unwrap();
    let error = write_config(&parent.join("config.json"), false, Some(0))
        .expect_err("writing below a file fails");
    assert!(error.contains("not-a-directory"), "{error}");
}

#[test]
fn config_with_debug_adds_the_debug_level() {
    assert_eq!(
        config(true, None),
        json!({
            "model": "fake/m",
            "session": {"idle_exit_ms": 3600000},
            "hub": {"idle_exit_ms": 1000},
            "diagnostics": {"level": "debug"}
        })
    );
}

/// Every direct `*.log` file is read, and only those; the order is not
/// promised, so the test compares sorted lists.
#[test]
fn read_logs_returns_each_direct_log_file() {
    let dir = TempDir::new("logs");
    fs::write(dir.path().join("session-s_a.log"), "session\n").unwrap();
    fs::write(dir.path().join("hub.log"), "hub\n").unwrap();
    fs::write(dir.path().join("notes.txt"), "not a log\n").unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let mut logs = read_logs(dir.path());
    logs.sort();
    assert_eq!(
        logs,
        vec![Ok("hub\n".to_owned()), Ok("session\n".to_owned())]
    );
}

#[test]
fn read_logs_of_a_missing_directory_is_empty() {
    let dir = TempDir::new("logs");
    fs::write(dir.path().join("a.log"), "present\n").unwrap();
    assert_eq!(read_logs(dir.path()), vec![Ok("present\n".to_owned())]);
    assert!(read_logs(&dir.path().join("absent")).is_empty());
}

#[test]
fn read_logs_names_a_log_path_it_cannot_read() {
    let dir = TempDir::new("logs");
    fs::create_dir(dir.path().join("bad.log")).unwrap();
    let logs = read_logs(dir.path());
    let [Err(err)] = logs.as_slice() else {
        panic!("one unreadable log, got {logs:?}");
    };
    assert!(err.contains("bad.log"), "{err}");
}

#[test]
fn the_relay_takes_the_fake_servers_loopback_address() {
    let addr = upstream_addr("http://127.0.0.1:41231").expect("a loopback URL parses");
    assert_eq!(addr.ip().to_string(), "127.0.0.1");
    assert_eq!(addr.port(), 41231);
}

#[test]
fn a_provider_url_without_its_scheme_or_address_is_a_setup_error() {
    for url in [
        "127.0.0.1:41231",
        "http://",
        "http://127.0.0.1:notaport",
        "",
    ] {
        assert!(
            upstream_addr(url).is_err(),
            "{url:?} holds no relay address"
        );
    }
}

#[test]
fn the_install_points_at_the_relay_only_when_paced() {
    let server = "http://127.0.0.1:41231";
    let relay = upstream_addr(server).expect("a loopback URL parses");
    assert_eq!(provider_base_url(server, None), server);
    assert_eq!(
        provider_base_url(server, Some(relay)),
        "http://127.0.0.1:41231"
    );
    let elsewhere = upstream_addr("http://127.0.0.1:1").expect("a loopback URL parses");
    assert_ne!(
        provider_base_url(server, Some(elsewhere)),
        provider_base_url(server, None)
    );
}

#[test]
fn a_paced_child_installs_beside_a_direct_one() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let home = Home::new(&exe).expect("a home copies the test binary");
    home.child_paced(Vec::<fakes::Response>::new())
        .expect("a paced child installs");
}

#[test]
fn an_unpaced_child_installs_beside_a_paced_one() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let home = Home::new(&exe).expect("a home copies the test binary");
    home.child(Vec::<fakes::Response>::new())
        .expect("an unpaced child installs");
}

/// A reader handing back at most 100 bytes per read: the relay's reads
/// land mid-reply, not only at its end.
struct Halves<'a> {
    rest: &'a [u8],
}

impl Read for Halves<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.rest.len().min(100).min(buf.len());
        buf[..n].copy_from_slice(&self.rest[..n]);
        self.rest = &self.rest[n..];
        Ok(n)
    }
}

fn dripped(input: &[u8], chunked: bool) -> (Vec<u8>, u32) {
    let mut out = Vec::new();
    let mut sleeps = 0u32;
    let mut sleep = |_: Duration| sleeps += 1;
    let mut up: &mut dyn Read = if chunked {
        &mut Halves { rest: input }
    } else {
        &mut &input[..]
    };
    drip_down(&mut out, &mut up, &mut sleep).expect("drips copy the reply");
    (out, sleeps)
}

#[test]
fn drips_split_a_read_into_steady_pieces() {
    let body = vec![b'x'; 2 * DRIP_BYTES + 40];
    let (out, sleeps) = dripped(&body, false);
    assert_eq!(out, body);
    // One pause past every piece, the last included: the rate stays
    // steady across the read.
    assert_eq!(sleeps, 3);
}

#[test]
fn drips_split_each_read_as_it_arrives() {
    let body = vec![b'x'; 2 * DRIP_BYTES + 40];
    let (out, sleeps) = dripped(&body, true);
    assert_eq!(out, body);
    // Two reads of 100 bytes: each read's pieces pause alike, so a
    // mid-reply read boundary drips like any other piece.
    assert_eq!(sleeps, 4);
}

#[test]
fn an_empty_reply_drips_nothing() {
    let (out, sleeps) = dripped(&[], false);
    assert!(out.is_empty());
    assert_eq!(sleeps, 0);
}

fn provider_reply(home: &Home, input: &str) -> Vec<u8> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};

    let url = home.server().url();
    let address: SocketAddr = url
        .strip_prefix("http://")
        .expect("the provider URL is HTTP")
        .parse()
        .expect("the provider URL has a socket address");
    let within = fakes::MUST_SUCCEED_WITHIN;
    let mut stream = TcpStream::connect_timeout(&address, within).expect("the provider connects");
    stream
        .set_read_timeout(Some(within))
        .expect("the provider read has a deadline");
    stream
        .set_write_timeout(Some(within))
        .expect("the provider write has a deadline");
    let body = json!({"input": [{"role": "user", "content": input}]}).to_string();
    write!(
        stream,
        "POST /v1/responses HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("the provider request is sent");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("the provider response completes");
    response
}

#[test]
fn attach_compaction_note_consumes_a_role_marked_scripted_reply() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let root = Home::new(&exe).expect("a home installs a provider");
    let mut prefix = crate::resume::LARGE.script_prefix().into_iter();
    let _turn_reply = prefix
        .next()
        .expect("the attach script starts with a turn reply");
    let note_reply = prefix
        .next()
        .expect("the attach script follows its turn with a note")
        .header("x-fiber-bench-note", "compaction-note");
    let expected_body = note_reply.body.clone();
    let home = root
        .child([note_reply])
        .expect("a child home scripts the attach note");

    let reply = provider_reply(
        &home,
        "Fiber is about to restart your context. Write a compaction note.",
    );
    let role = b"x-fiber-bench-note: compaction-note";
    assert!(
        reply.windows(role.len()).any(|part| part == role),
        "the role header survives the provider response"
    );
    assert!(
        reply.ends_with(&expected_body),
        "the foreground note consumes the role-marked reply"
    );
    assert_eq!(home.server().requests().len(), 1);
}

#[test]
fn the_attach_fixture_marks_its_compaction_note_by_role() {
    let prefix = crate::resume::LARGE.script_prefix();
    let note = prefix
        .get(1)
        .expect("the attach script puts its first note after its first turn");

    assert!(
        note.headers
            .iter()
            .any(|(name, value)| { name == "x-fiber-bench-note" && value == "compaction-note" })
    );
}

#[test]
fn a_background_note_with_focus_instructions_keeps_the_turn_reply_script() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let root = Home::new(&exe).expect("a home installs a provider");
    let expected = crate::busy::text_reply("turn reply", 0);
    let expected_body = expected.body.clone();
    let home = root
        .child([expected])
        .expect("a child home scripts a turn reply");

    let note = provider_reply(
        &home,
        concat!(
            "Fiber is about to restart your context. Write a compaction note.\n\n",
            "The person asked that the next stretch of work focus on:\n\n",
            "focus on tests"
        ),
    );
    assert!(
        note.starts_with(b"HTTP/1.1 200"),
        "the focused note is answered"
    );
    let turn = provider_reply(&home, "continue the turn");
    assert!(
        turn.ends_with(&expected_body),
        "focus instructions do not consume the turn reply"
    );
}
