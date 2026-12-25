//! Tests beside [`super::WebFetch`]: the tool against `fakes::ProviderServer`
//! on 127.0.0.1 and a fake clock. Every blocking `run` is on a thread whose
//! result is received with a named deadline.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, Weak};
use std::thread;
use std::time::Duration;

use contract::ErrorCode;
use contract::clock::Wake;
use contract::diag::{DebugLog, HttpRequest, Purpose};
use contract::shapes::Effect;
use contract::tool::{Cancel, EffectsError, Output, Tool};
use fakes::Deadline;
use fakes::clock::FakeClock;
use fakes::{CancelToken, ConnectProxy, ProviderServer, Recorder, Response, TempDir};
use serde_json::{Map, Value, json};

use super::{Kind, WebFetch, kind_of, read_up_to};
use crate::web_fetch::http::Head;

/// How long a test waits for a fetch to finish.
const WITHIN: Duration = Duration::from_secs(30);

/// How long a test waits for a fake-clock waiter or a request to arrive.
const SIGNAL: Duration = Duration::from_secs(10);

const DOWNLOAD_PIECE: usize = 64 * 1024;
const TEN_MIB: usize = 10 * 1024 * 1024;

const METADATA: IpAddr = IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254));

fn arguments(url: &str) -> Map<String, Value> {
    let Value::Object(map) = json!({ "url": url }) else {
        unreachable!("an object");
    };
    map
}

/// Setup for a test's fetch. The fields these set are private to `web_fetch`,
/// and this module is its child, so the setup reaches them and nothing else does.
impl WebFetch {
    /// Looks names up with `resolve`.
    fn resolving_by(mut self, resolve: super::Resolve) -> Self {
        self.resolve = resolve;
        self
    }

    /// Writes each artifact through `wrap`'s writer around its file.
    fn writing_artifacts_through(mut self, wrap: super::download::Wrap) -> Self {
        self.wrap = Some(wrap);
        self
    }

    fn signaling_headers_received(mut self, signal: mpsc::Sender<()>) -> Self {
        self.headers_received = Some(signal);
        self
    }

    fn signaling_body_progress(mut self, signal: mpsc::Sender<u64>) -> Self {
        self.body_progress = Some(signal);
        self
    }
}

fn response(status: u16, content_type: Option<&str>, body: impl Into<Vec<u8>>) -> Response {
    Response {
        status,
        headers: content_type
            .map(|ty| ("content-type".to_owned(), ty.to_owned()))
            .into_iter()
            .collect(),
        body: body.into(),
        drop_connection: false,
        stall: false,
    }
}

fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Response {
    response(200, Some(content_type), body)
}

fn redirect(status: u16, location: &str) -> Response {
    Response {
        status,
        headers: vec![("location".to_owned(), location.to_owned())],
        body: b"moved".to_vec(),
        drop_connection: false,
        stall: false,
    }
}

/// A sink that records every `http_request` line.
struct Lines {
    lines: Mutex<Vec<HttpRequest>>,
}

impl Lines {
    fn lines(&self) -> Vec<HttpRequest> {
        self.lines.lock().unwrap().clone()
    }
}

impl DebugLog for Lines {
    fn debugging(&self) -> bool {
        true
    }

    fn http_request(&self, request: &HttpRequest) {
        self.lines.lock().unwrap().push(request.clone());
    }
}

struct Rig {
    dir: TempDir,
    clock: Arc<FakeClock>,
    tool: Arc<WebFetch>,
    lines: Arc<Lines>,
}

impl Rig {
    fn observed(dir: &TempDir, clock: &Arc<FakeClock>) -> (Arc<WebFetch>, Arc<Lines>) {
        let lines = Arc::new(Lines {
            lines: Mutex::new(Vec::new()),
        });
        let tool = Arc::new(
            WebFetch::new(dir.path().join("artifacts"), clock.clone())
                .with_proxy(None)
                .with_diagnostics(lines.clone()),
        );
        (tool, lines)
    }

    fn new() -> Self {
        let dir = TempDir::new("fiber-web-fetch");
        let clock = FakeClock::new();
        let (tool, lines) = Self::observed(&dir, &clock);
        Self {
            dir,
            clock,
            tool,
            lines,
        }
    }

    fn with(self, change: impl FnOnce(WebFetch) -> WebFetch) -> Self {
        // The tool is rebuilt, so the change sees the same shape as a
        // fresh `new`: proxy fixed, diagnostics installed on this rig's
        // sink.
        let tool = WebFetch::new(self.dir.path().join("artifacts"), self.clock.clone())
            .with_proxy(None)
            .with_diagnostics(self.lines.clone());
        Self {
            tool: Arc::new(change(tool)),
            ..self
        }
    }

    fn lines(&self) -> Vec<HttpRequest> {
        self.lines.lines()
    }

    fn artifacts(&self) -> std::path::PathBuf {
        self.dir.path().join("artifacts")
    }

    /// Starts a fetch of `url` on a thread.
    fn start(&self, url: &str) -> Call {
        let tool = Arc::clone(&self.tool);
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let args = arguments(url);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let output = tool.run(&args, &token, &Recorder::default());
            // The test may have stopped waiting.
            match tx.send(output) {
                Ok(()) | Err(_) => {}
            }
        });
        Call { rx, cancel }
    }

    #[track_caller]
    fn fetch(&self, url: &str) -> Output {
        self.start(url).wait()
    }
}

struct Call {
    rx: Receiver<Output>,
    cancel: CancelToken,
}

impl Call {
    #[track_caller]
    fn wait(&self) -> Output {
        Deadline::after(WITHIN)
            .recv(&self.rx)
            .expect("the fetch finished within its deadline")
    }
}

fn code(output: &Output) -> Option<ErrorCode> {
    output.error.as_ref().map(|error| error.code.clone())
}

/// Asserts the line carries `web_fetch`'s fixed shape: its purpose, no
/// identity, model, host or path, no request body, and the first attempt.
#[track_caller]
fn assert_fixed(line: &HttpRequest) {
    assert_eq!(line.purpose(), Purpose::WebFetch);
    assert_eq!(line.identity(), None);
    assert_eq!(line.model, None);
    assert_eq!(line.host, None);
    assert_eq!(line.path, None);
    assert_eq!(line.request_bytes, 0);
    assert_eq!(line.attempt, 1);
    assert_eq!(line.first_token_ms, None);
}

fn serve(script: impl IntoIterator<Item = Response>) -> ProviderServer {
    ProviderServer::start(script).unwrap()
}

#[test]
fn the_result_begins_with_the_final_url_status_and_content_type() {
    let server = serve([ok("text/plain; charset=utf-8", "hello")]);
    let url = format!("{}/page", server.url());
    let output = Rig::new().fetch(&url);
    assert_eq!(code(&output), None);
    assert_eq!(
        fakes::text_of(&output),
        format!("{url} 200 text/plain; charset=utf-8\n\nhello")
    );
}

#[test]
fn the_content_type_is_shown_as_the_server_sent_it() {
    let server = serve([ok("TEXT/Plain ;Charset=X", "x")]);
    let url = format!("{}/", server.url());
    let output = Rig::new().fetch(&url);
    assert_eq!(
        fakes::text_of(&output),
        format!("{url} 200 TEXT/Plain ;Charset=X\n\nx")
    );
}

#[test]
fn html_comes_back_as_markdown() {
    let body = "<html><head><title>T</title><script>x()</script></head><body><h1>Hi</h1><p>a <a href=\"/b\">b</a></p></body></html>";
    let server = serve([ok("text/html; charset=utf-8", body)]);
    let rig = Rig::new();
    let url = format!("{}/", server.url());
    let output = rig.fetch(&url);
    let text = fakes::text_of(&output);
    let first = text.lines().next().unwrap();
    let prefix = format!("{url} 200 text/html; charset=utf-8; raw page at ");
    let path = first.strip_prefix(&prefix).unwrap();
    assert_eq!(fs::read(path).unwrap(), body.as_bytes());
    assert_eq!(
        text,
        format!("{prefix}{path}\n\n# T\n\n# Hi\n\na [b](/b)\n")
    );
}

#[test]
fn web_fetch_decodes_gzip_and_deflate_before_content_type_handling() {
    const HTML: &[u8] = b"<h1>Encoded</h1><p>decoded body</p>";
    // Static gzip and zlib-wrapped deflate bodies for HTML above.
    let responses = [
        (
            "gzip",
            vec![
                0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0xb3, 0xc9, 0x30, 0xb4,
                0x73, 0xcd, 0x4b, 0xce, 0x4f, 0x49, 0x4d, 0xb1, 0xd1, 0x07, 0xb2, 0x6d, 0x0a, 0xec,
                0x52, 0x52, 0xc1, 0x5c, 0x85, 0xa4, 0xfc, 0x94, 0x4a, 0x1b, 0xfd, 0x02, 0x3b, 0x00,
                0xb8, 0x1f, 0x6c, 0x14, 0x23, 0x00, 0x00, 0x00,
            ],
        ),
        (
            "deflate",
            vec![
                0x78, 0x9c, 0xb3, 0xc9, 0x30, 0xb4, 0x73, 0xcd, 0x4b, 0xce, 0x4f, 0x49, 0x4d, 0xb1,
                0xd1, 0x07, 0xb2, 0x6d, 0x0a, 0xec, 0x52, 0x52, 0xc1, 0x5c, 0x85, 0xa4, 0xfc, 0x94,
                0x4a, 0x1b, 0xfd, 0x02, 0x3b, 0x00, 0xce, 0x2c, 0x0b, 0xa1,
            ],
        ),
    ];
    for (encoding, bytes) in responses {
        let response = ok("text/html; charset=utf-8", bytes).header("content-encoding", encoding);
        let server = serve([response]);
        let rig = Rig::new();
        let url = format!("{}/", server.url());
        let output = rig.fetch(&url);
        assert_eq!(
            code(&output),
            None,
            "{encoding}: {}",
            fakes::text_of(&output)
        );
        let text = fakes::text_of(&output);
        assert!(
            text.contains("\n\n# Encoded\n\ndecoded body\n"),
            "{encoding}: {text}"
        );
        let path = text
            .lines()
            .next()
            .unwrap()
            .rsplit_once("; raw page at ")
            .unwrap()
            .1;
        assert_eq!(fs::read(path).unwrap(), HTML, "{encoding}");
    }
}

#[test]
fn an_html_page_is_saved_raw_byte_for_byte() {
    // Bytes that are not valid UTF-8 survive in the saved page.
    let body: Vec<u8> = b"<p>a\xffb</p>".to_vec();
    let server = serve([ok("text/html", body.clone())]);
    let rig = Rig::new();
    let url = format!("{}/", server.url());
    let output = rig.fetch(&url);
    assert_eq!(code(&output), None);
    let text = fakes::text_of(&output);
    let first = text.lines().next().unwrap();
    assert!(
        first.starts_with(&format!("{url} 200 text/html; raw page at ")),
        "{first}"
    );
    let path = first.rsplit_once("; raw page at ").unwrap().1;
    assert!(path.ends_with(".html"), "{path}");
    assert_eq!(fs::read(path).unwrap(), body);
}

#[test]
fn a_shift_jis_page_named_by_the_header_converts_with_its_text_intact() {
    let mut body = b"<p>".to_vec();
    body.extend_from_slice(&[0x82, 0xa0]);
    body.extend_from_slice(b"</p>");
    let server = serve([ok("text/html; charset=shift_jis", body.clone())]);
    let rig = Rig::new();
    let output = rig.fetch(&server.url());
    let text = fakes::text_of(&output);
    assert!(text.contains("\u{3042}"), "{text}");
    let path = text
        .lines()
        .next()
        .unwrap()
        .rsplit_once("; raw page at ")
        .unwrap()
        .1;
    assert_eq!(fs::read(path).unwrap(), body);
}

#[test]
fn a_latin1_page_named_only_by_its_meta_converts_with_its_text_intact() {
    let mut body = b"<meta charset=\"windows-1252\"><p>".to_vec();
    body.extend_from_slice(&[0xe9]);
    body.extend_from_slice(b"</p>");
    let server = serve([ok("text/html", body.clone())]);
    let rig = Rig::new();
    let output = rig.fetch(&server.url());
    let text = fakes::text_of(&output);
    assert!(text.contains("\u{e9}"), "{text}");
    let path = text
        .lines()
        .next()
        .unwrap()
        .rsplit_once("; raw page at ")
        .unwrap()
        .1;
    assert_eq!(fs::read(path).unwrap(), body);
}

#[test]
fn an_html_page_with_no_charset_reads_as_utf8_with_replacement() {
    let body: Vec<u8> = b"<p>a\xffb</p>".to_vec();
    let server = serve([ok("text/html", body)]);
    let output = Rig::new().fetch(&server.url());
    assert!(
        fakes::text_of(&output).contains("a\u{fffd}b"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn an_html_download_that_cannot_be_saved_is_a_tool_error() {
    let server = serve([ok("text/html", "<p>x</p>")]);
    let rig = Rig::new();
    fs::write(rig.artifacts(), "a file where the directory goes").unwrap();
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::ToolError));
    assert!(
        fakes::text_of(&output).contains("could not save"),
        "{}",
        fakes::text_of(&output)
    );
}

/// A writer that takes `room` bytes, then fails every write.
struct FillsUp {
    file: fs::File,
    room: usize,
}

impl std::io::Write for FillsUp {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.room {
            return Err(std::io::Error::other("the disk is full"));
        }
        self.room -= bytes.len();
        self.file.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Wraps each artifact in a writer that fills up after 1 MiB.
fn fills_up_after_a_mib(tool: WebFetch) -> WebFetch {
    tool.writing_artifacts_through(Arc::new(|file| {
        Box::new(FillsUp {
            file,
            room: 1 << 20,
        })
    }))
}

/// Wraps each artifact in a writer that fills up after two download pieces.
fn fills_up_after_two_pieces(tool: WebFetch) -> WebFetch {
    tool.writing_artifacts_through(Arc::new(|file| {
        Box::new(FillsUp {
            file,
            room: 2 * DOWNLOAD_PIECE,
        })
    }))
}

/// Whether `artifacts/` holds no file.
fn no_file_in(rig: &Rig) -> bool {
    fs::read_dir(rig.artifacts()).map_or(true, |mut entries| entries.next().is_none())
}

#[test]
fn an_html_download_whose_write_fails_is_a_tool_error_and_leaves_no_file() {
    // Two pieces of room and four pieces of page: the writer takes two
    // pieces, then fails mid-stream.
    let server = serve([ok("text/html", "<p>x</p>".repeat(4 * DOWNLOAD_PIECE / 8))]);
    let rig = Rig::new().with(fills_up_after_two_pieces);
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::ToolError));
    let message = fakes::text_of(&output);
    let prefix = format!(
        "could not save the download to {}/w_",
        rig.artifacts().display()
    );
    assert!(message.starts_with(&prefix), "{message}");
    assert!(message.ends_with(".html: the disk is full.\n"), "{message}");
    assert!(no_file_in(&rig), "the partial file is removed");
}

#[test]
fn xhtml_comes_back_as_markdown() {
    let server = serve([ok("application/xhtml+xml", "<p>x</p>")]);
    let output = Rig::new().fetch(&server.url());
    assert!(
        fakes::text_of(&output).ends_with("\n\nx\n"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn text_json_and_xml_come_back_as_they_are() {
    for (content_type, body) in [
        ("text/plain", "a  <b>\n\n  c"),
        ("application/json", "{\"a\": [1,  2]}"),
        ("application/xml", "<a>  <b/> </a>"),
        ("text/css", "p > a { }"),
        ("application/ld+json", "{}"),
        ("application/atom+xml", "<feed/>"),
        ("image/svg+xml", "<svg><text>hi</text></svg>"),
        ("text/xml", "<a/>"),
    ] {
        let server = serve([ok(content_type, body)]);
        let url = format!("{}/", server.url());
        let output = Rig::new().fetch(&url);
        assert_eq!(
            fakes::text_of(&output),
            format!("{url} 200 {content_type}\n\n{body}"),
            "{content_type}"
        );
    }
}

#[test]
fn text_is_decoded_as_utf8_with_invalid_bytes_replaced() {
    let server = serve([ok("text/plain", b"a\xffb".to_vec())]);
    let output = Rig::new().fetch(&server.url());
    assert!(
        fakes::text_of(&output).ends_with("\n\na\u{fffd}b"),
        "{}",
        fakes::text_of(&output)
    );
}

/// The path a "Saved to" line names.
fn saved_path(output: &Output) -> String {
    let text = fakes::text_of(output);
    let line = text
        .lines()
        .find(|line| line.starts_with("Saved to "))
        .unwrap();
    let rest = line.strip_prefix("Saved to ").unwrap();
    let (path, tail) = rest.rsplit_once(" (").unwrap();
    assert!(tail.ends_with(" bytes). Read it with `read`."), "{line}");
    path.to_owned()
}

#[test]
fn a_pdf_and_each_image_type_are_saved_as_downloaded() {
    let bytes: Vec<u8> = (0..=255u8).chain(0..=255u8).collect();
    for (content_type, extension) in [
        ("application/pdf", "pdf"),
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/gif", "gif"),
        ("image/webp", "webp"),
        ("IMAGE/PNG; q=1", "png"),
    ] {
        let server = serve([ok(content_type, bytes.clone())]);
        let rig = Rig::new();
        let url = format!("{}/f", server.url());
        let output = rig.fetch(&url);
        assert_eq!(
            code(&output),
            None,
            "{content_type}: {}",
            fakes::text_of(&output)
        );
        let path = saved_path(&output);
        let file = std::path::Path::new(&path);
        assert_eq!(file.parent().unwrap(), rig.artifacts(), "{content_type}");
        let name = file.file_name().unwrap().to_str().unwrap();
        let stem = name.strip_suffix(&format!(".{extension}")).unwrap();
        let hex = stem.strip_prefix("w_").unwrap();
        assert_eq!(hex.len(), 16, "{name}");
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
        assert_eq!(fs::read(file).unwrap(), bytes, "{content_type}");
        assert_eq!(
            fakes::text_of(&output),
            format!(
                "{url} 200 {content_type}\n\nSaved to {path} ({} bytes). Read it with `read`.\n",
                bytes.len()
            )
        );
    }
}

#[test]
fn every_fetch_saves_under_a_fresh_name() {
    let server = serve([ok("image/png", "a"), ok("image/png", "b")]);
    let rig = Rig::new();
    let first = saved_path(&rig.fetch(&server.url()));
    let second = saved_path(&rig.fetch(&server.url()));
    assert_ne!(first, second);
    assert_eq!(fs::read(first).unwrap(), b"a");
    assert_eq!(fs::read(second).unwrap(), b"b");
}

#[test]
fn a_download_that_cannot_be_saved_is_a_tool_error() {
    let server = serve([ok("application/pdf", "x")]);
    let rig = Rig::new();
    fs::write(rig.artifacts(), "a file where the directory goes").unwrap();
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::ToolError));
    assert!(
        fakes::text_of(&output).contains("could not save"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn another_content_type_fails_unsupported_with_its_type_and_size() {
    let server = serve([ok("application/octet-stream", vec![0u8; 1234])]);
    let output = Rig::new().fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::UnsupportedFile));
    let message = fakes::text_of(&output);
    assert!(message.contains("`application/octet-stream`"), "{message}");
    assert!(message.contains("1234 bytes"), "{message}");
}

#[test]
fn a_missing_content_type_fails_unsupported_with_its_size() {
    let server = serve([response(200, None, "abc")]);
    let output = Rig::new().fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::UnsupportedFile));
    let message = fakes::text_of(&output);
    assert!(message.contains("no content type"), "{message}");
    assert!(message.contains("3 bytes"), "{message}");
}

#[test]
fn a_page_past_the_loops_cut_comes_back_whole() {
    let paragraph = "<p>0123456789 0123456789 0123456789</p>";
    let html = paragraph.repeat(20 * 1024 / paragraph.len() + 1);
    assert!(html.len() > 20 * 1024);
    let server = serve([ok("text/html", html)]);
    let output = Rig::new().fetch(&server.url());
    let expected = "0123456789 0123456789 0123456789\n\n".repeat(20 * 1024 / paragraph.len() + 1);
    let body = fakes::text_of(&output);
    let body = body.split_once("\n\n").unwrap().1;
    assert_eq!(body, format!("{}\n", expected.trim_end()));
    assert!(body.len() > 16 * 1024);
    assert_eq!(
        super::WebFetch::new(std::path::PathBuf::new(), FakeClock::new()).bound(),
        contract::tool::Bound::DEFAULT
    );
}

#[test]
fn a_download_of_exactly_ten_mib_succeeds() {
    let server = serve([ok("text/plain", vec![b'a'; TEN_MIB])]);
    let output = Rig::new().fetch(&server.url());
    assert_eq!(code(&output), None);
    assert!(fakes::text_of(&output).len() > TEN_MIB);
}

#[test]
fn a_download_one_byte_past_ten_mib_fails_too_large() {
    let server = serve([ok("text/plain", vec![b'a'; TEN_MIB + 1])]);
    let output = Rig::new().fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::TooLarge));
    assert!(
        fakes::text_of(&output).contains("10485760"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn a_download_too_large_for_a_saved_type_is_too_large_too() {
    let server = serve([ok("application/pdf", vec![0u8; TEN_MIB + 1])]);
    let rig = Rig::new();
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::TooLarge));
    assert!(no_file_in(&rig), "nothing was kept");
}

#[test]
fn a_status_outside_2xx_fails_http_error_with_the_start_of_the_body() {
    let server = serve([response(404, Some("text/plain"), "no such page")]);
    let url = format!("{}/missing", server.url());
    let output = Rig::new().fetch(&url);
    assert_eq!(code(&output), Some(ErrorCode::HttpError));
    assert_eq!(
        fakes::text_of(&output),
        format!("HTTP 404 from {url}. The body begins:\nno such page\n")
    );
}

#[test]
fn statuses_at_the_edges_of_2xx() {
    for (status, succeeds) in [
        (200, true),
        (204, true),
        (299, true),
        (300, false),
        (400, false),
        (500, false),
        (503, false),
    ] {
        let server = serve([response(status, Some("text/plain"), "b")]);
        let output = Rig::new().fetch(&server.url());
        assert_eq!(
            code(&output).is_none(),
            succeeds,
            "{status}: {}",
            fakes::text_of(&output)
        );
    }
}

/// A tool for calling `read_reply` directly: the heads given it name no
/// content type, so it saves nothing.
fn direct_tool() -> WebFetch {
    WebFetch::new(
        std::path::PathBuf::from("/nonexistent/artifacts"),
        FakeClock::new(),
    )
}

#[test]
fn the_classification_of_a_status_at_the_edges_of_2xx() {
    let reply = |status: u16| {
        let head = Head {
            status,
            content_type: None,
            content_encoding: None,
            location: None,
            content_length: None,
        };
        match direct_tool()
            .read_reply(head, &mut &b"body"[..], &|| false)
            .unwrap()
        {
            super::Reply::Page(..) => "page",
            super::Reply::Refused(..) => "refused",
            super::Reply::Redirect(_) => "redirect",
        }
    };
    assert_eq!(reply(199), "refused");
    assert_eq!(reply(200), "page");
    assert_eq!(reply(299), "page");
    assert_eq!(reply(300), "refused");
    assert_eq!(reply(301), "refused");
}

#[test]
fn a_body_is_read_into_room_reserved_for_its_stated_length_never_past_the_limit() {
    let body = b"0123456789";
    let read = |limit: u64, hint: Option<u64>| read_up_to(&mut &body[..], limit, hint).unwrap();
    let exact = read(20, Some(10));
    assert_eq!(exact, body);
    assert_eq!(exact.capacity(), 10, "the stated length is reserved");
    let over = read(5, Some(100));
    assert_eq!(over, b"01234");
    assert_eq!(over.capacity(), 5, "never more than the limit is reserved");
    let none = read(20, None);
    assert_eq!(none, body);
    assert!(none.capacity() >= 10);
    let short = read(5, Some(3));
    assert_eq!(
        short, b"01234",
        "a body longer than stated is still cut at the limit"
    );
}

#[test]
fn only_a_redirect_status_with_a_location_redirects() {
    let reply = |status: u16, location: Option<&str>| {
        let head = Head {
            status,
            content_type: None,
            content_encoding: None,
            location: location.map(str::to_owned),
            content_length: None,
        };
        matches!(
            direct_tool()
                .read_reply(head, &mut &b""[..], &|| false)
                .unwrap(),
            super::Reply::Redirect(_)
        )
    };
    for status in [301, 302, 303, 307, 308] {
        assert!(reply(status, Some("/x")), "{status}");
        assert!(!reply(status, None), "{status} without a location");
    }
    for status in [200, 204, 300, 304, 305, 306, 309, 404] {
        assert!(!reply(status, Some("/x")), "{status} is not a redirect");
    }
}

#[test]
fn the_error_body_is_cut_at_2048_bytes() {
    let server = serve([response(500, Some("text/plain"), "x".repeat(3000))]);
    let output = Rig::new().fetch(&server.url());
    let message = fakes::text_of(&output);
    let body = message
        .split_once("begins:\n")
        .unwrap()
        .1
        .trim_end_matches('\n');
    assert_eq!(body.len(), 2048);
}

#[test]
fn an_error_body_cut_inside_a_character_ends_before_it() {
    let server = serve([response(500, Some("text/plain"), "\u{e9}".repeat(1500))]);
    let output = Rig::new().fetch(&server.url());
    let message = fakes::text_of(&output);
    let body = message
        .split_once("begins:\n")
        .unwrap()
        .1
        .trim_end_matches('\n');
    assert_eq!(body.len(), 2048);
    assert!(!body.contains('\u{fffd}'));
}

#[test]
fn only_the_start_of_an_error_body_is_read() {
    // Two connections would need two responses: the second hop is none.
    let server = serve([response(500, Some("text/plain"), "y".repeat(1_000_000))]);
    let output = Rig::new().fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::HttpError));
    assert!(fakes::text_of(&output).len() < 4096);
}

#[test]
fn a_3xx_without_a_location_is_an_http_error() {
    for status in [300, 304, 305] {
        let server = serve([response(status, Some("text/plain"), "meh")]);
        let output = Rig::new().fetch(&server.url());
        assert_eq!(code(&output), Some(ErrorCode::HttpError), "{status}");
        assert!(fakes::text_of(&output).starts_with(&format!("HTTP {status} from ")));
    }
}

#[test]
fn every_redirect_status_is_followed_with_a_get() {
    for status in [301, 302, 303, 307, 308] {
        let server = serve([redirect(status, "/there"), ok("text/plain", "arrived")]);
        let output = Rig::new().fetch(&format!("{}/here", server.url()));
        assert_eq!(code(&output), None, "{status}");
        assert!(fakes::text_of(&output).ends_with("\n\narrived"), "{status}");
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|r| r.method == "GET" && r.body.is_empty())
        );
        assert_eq!(requests[1].path, "/there");
    }
}

#[test]
fn the_final_url_is_the_one_after_the_redirects() {
    let server = serve([redirect(302, "/b"), ok("text/plain", "x")]);
    let output = Rig::new().fetch(&format!("{}/a", server.url()));
    assert!(
        fakes::text_of(&output).starts_with(&format!("{}/b 200 text/plain", server.url())),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn a_relative_location_is_joined_to_the_current_url() {
    let server = serve([
        redirect(302, "next"),
        redirect(302, "../up"),
        redirect(302, "?q=1"),
        ok("text/plain", "x"),
    ]);
    Rig::new().fetch(&format!("{}/a/b/c", server.url()));
    let paths: Vec<_> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        ["/a/b/c", "/a/b/next", "/a/b/../up", "/a/b/../up?q=1"]
    );
}

#[test]
fn a_location_header_name_is_matched_without_regard_to_case() {
    let mut moved = redirect(302, "/z");
    moved.headers = vec![("LoCaTiOn".to_owned(), "/z".to_owned())];
    let server = serve([moved, ok("text/plain", "x")]);
    let output = Rig::new().fetch(&server.url());
    assert_eq!(code(&output), None);
}

#[test]
fn ten_redirects_are_followed_and_the_eleventh_fails() {
    // `docs/tools.md`, "Web fetch and web search": ten hops are followed; the eleventh fails.
    let ten: Vec<_> = (1..=10).map(|n| redirect(302, &format!("/{n}"))).collect();
    let server = serve(ten.into_iter().chain([ok("text/plain", "end")]));
    let output = Rig::new().fetch(&format!("{}/0", server.url()));
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    assert!(fakes::text_of(&output).ends_with("\n\nend"));
    assert_eq!(server.requests().len(), 11);

    let eleven: Vec<_> = (1..=11).map(|n| redirect(302, &format!("/{n}"))).collect();
    let server = serve(eleven.into_iter().chain([ok("text/plain", "never")]));
    let output = Rig::new().fetch(&format!("{}/0", server.url()));
    assert_eq!(code(&output), Some(ErrorCode::HttpError));
    assert!(
        fakes::text_of(&output).contains("more than 10 redirects"),
        "{}",
        fakes::text_of(&output)
    );
    assert_eq!(
        server.requests().len(),
        11,
        "the twelfth request is never sent"
    );
}

#[test]
fn a_redirect_chain_writes_one_line_per_hop() {
    let server = serve([redirect(302, "/there"), ok("text/plain", "arrived")]);
    // The second hop's response is held, so the clock moves between the
    // hops: the first line stamps the start, the second the later stamps.
    server.hold_from(2, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN).left());
    let rig = Rig::new();
    let call = rig.start(&format!("{}/here", server.url()));
    assert!(
        server.await_requests(2, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "both hops are in flight"
    );
    rig.clock.advance_when_parked(
        Some(rig.clock.origin() + Duration::from_secs(60)),
        None,
        Duration::from_secs(5),
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    server.release();
    let output = call.wait();
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": one line per actual HTTP request, each redirect hop included.
    assert_eq!(lines.len(), 2);
    for line in &lines {
        assert_fixed(line);
        assert!(line.headers_ms.is_some());
        assert!(line.headers_ms.unwrap() <= line.total_ms);
    }
    assert_eq!(lines[0].status, Some(302));
    assert_eq!(lines[0].response_bytes, 0);
    assert_eq!(lines[0].headers_ms, Some(0));
    assert_eq!(lines[0].total_ms, 0);
    assert_eq!(lines[1].status, Some(200));
    assert_eq!(
        lines[1].response_bytes,
        u64::try_from("arrived".len()).unwrap()
    );
    assert_eq!(lines[1].headers_ms, Some(5_000));
    assert_eq!(lines[1].total_ms, 5_000);
}

#[test]
fn a_redirect_limit_keeps_every_hop_then_fails_silent() {
    // `docs/tools.md`, "Web fetch and web search": an eleventh redirect is not followed.
    let eleven: Vec<_> = (1..=11).map(|n| redirect(302, &format!("/{n}"))).collect();
    let server = serve(eleven.into_iter().chain([ok("text/plain", "never")]));
    let rig = Rig::new();
    let output = rig.fetch(&format!("{}/0", server.url()));
    assert_eq!(code(&output), Some(ErrorCode::HttpError));
    assert_eq!(
        server.requests().len(),
        11,
        "the twelfth request is never sent"
    );
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": one line per actual HTTP request, each redirect hop included.
    assert_eq!(lines.len(), 11, "every hop kept its line");
    for line in &lines {
        assert_fixed(line);
        assert_eq!(line.status, Some(302));
        assert_eq!(line.response_bytes, 0);
    }
}

#[test]
fn a_redirect_to_a_blocked_address_keeps_the_first_line_only() {
    // `docs/tools.md`, "Web fetch and web search": each hop refuses link-local addresses.
    let server = serve([
        redirect(302, "http://169.254.169.254/"),
        ok("text/plain", "never"),
    ]);
    let rig = Rig::new();
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::BlockedHost));
    assert_eq!(server.requests().len(), 1);
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": one line per actual HTTP request; a request never sent writes none.
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].status, Some(302));
}

#[test]
fn a_redirect_to_an_invalid_target_keeps_the_first_line_only() {
    // `docs/tools.md`, "Web fetch and web search": a redirect to an unparseable URL fails.
    let server = serve([redirect(302, "ftp://example.com/x")]);
    let rig = Rig::new();
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::HttpError));
    assert_eq!(server.requests().len(), 1);
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": one line per actual HTTP request; a request never sent writes none.
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].status, Some(302));
}

#[test]
fn a_redirect_to_another_scheme_is_an_http_error_naming_it() {
    for location in [
        "ftp://example.com/x",
        "mailto:a@b.c",
        "file:///etc/passwd",
        "http://",
    ] {
        let server = serve([redirect(302, location)]);
        let output = Rig::new().fetch(&server.url());
        assert_eq!(code(&output), Some(ErrorCode::HttpError), "{location}");
        assert!(
            fakes::text_of(&output).contains(location),
            "{}",
            fakes::text_of(&output)
        );
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn http_is_fetched_as_written_and_the_fragment_is_not_sent() {
    let server = serve([ok("text/plain", "x")]);
    let url = format!("{}/p?q=1", server.url());
    let output = Rig::new().fetch(&format!("{url}#frag"));
    assert!(
        fakes::text_of(&output).starts_with(&format!("{url} 200 ")),
        "{}",
        fakes::text_of(&output)
    );
    assert!(url.starts_with("http://"));
    assert_eq!(server.requests()[0].path, "/p?q=1");
}

#[test]
fn a_bad_url_in_run_is_invalid_arguments() {
    let rig = Rig::new();
    for url in ["example.com", "ftp://example.com/", "http://", ""] {
        let output = rig.fetch(url);
        assert_eq!(code(&output), Some(ErrorCode::InvalidArguments), "{url:?}");
    }
    let tool = Arc::clone(&rig.tool);
    for args in [json!({}), json!({"url": 5})] {
        let Value::Object(args) = args else {
            unreachable!()
        };
        let output = tool.run(&args, &CancelToken::new(), &Recorder::default());
        assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    }
}

/// The addresses a resolver hands out: `answers` by name, else loopback.
fn resolver_for(name: &'static str, answer: IpAddr) -> super::Resolve {
    Arc::new(move |host, port| {
        if host == name {
            Ok(vec![SocketAddr::new(answer, port)])
        } else {
            Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
        }
    })
}

#[test]
fn a_name_the_resolver_maps_is_fetched_at_the_address_it_gave() {
    let server = serve([ok("text/plain", "x")]);
    let port = server.url().rsplit(':').next().unwrap().to_owned();
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None)
            .resolving_by(resolver_for("mapped.test", IpAddr::V4(Ipv4Addr::LOCALHOST)))
    });
    let url = format!("http://mapped.test:{port}/x");
    let output = rig.fetch(&url);
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    assert!(fakes::text_of(&output).starts_with(&format!("{url} 200 ")));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_redirect_to_the_metadata_address_is_blocked_before_any_request() {
    // `docs/tools.md`, "Web fetch and web search": every redirect hop is checked before connecting.
    for target in [
        "http://169.254.169.254/latest/meta-data/",
        "http://169.254.0.1/",
        "http://[fe80::1]/",
        "http://[::ffff:169.254.169.254]/",
        "http://[fd00:ec2::254]/",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://METADATA.GOOGLE.INTERNAL./",
        "http://metadata.goog/",
    ] {
        let server = serve([redirect(302, target), ok("text/plain", "never")]);
        let output = Rig::new().fetch(&server.url());
        assert_eq!(
            code(&output),
            Some(ErrorCode::BlockedHost),
            "{target}: {}",
            fakes::text_of(&output)
        );
        assert_eq!(server.requests().len(), 1, "{target}");
    }
}

#[test]
fn a_url_written_as_a_blocked_address_is_blocked_too() {
    let rig = Rig::new();
    for url in [
        "http://169.254.169.254/",
        "http://[fe80::1]/",
        "http://[::ffff:a9fe:a9fe]/",
        "http://[::ffff:169.254.169.254]:8080/x",
        "http://metadata.google.internal/",
        "http://metadata.google.internal:80/",
    ] {
        let output = rig.fetch(url);
        assert_eq!(
            code(&output),
            Some(ErrorCode::BlockedHost),
            "{url}: {}",
            fakes::text_of(&output)
        );
    }
}

#[test]
fn a_decimal_form_of_the_metadata_address_is_blocked_after_resolution() {
    let output = Rig::new().fetch("http://2852039166/");
    assert_eq!(
        code(&output),
        Some(ErrorCode::BlockedHost),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn a_name_that_resolves_to_a_blocked_address_is_blocked_and_nothing_is_sent() {
    let server = serve([ok("text/plain", "never")]);
    let port = server.url().rsplit(':').next().unwrap().to_owned();
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None)
            .resolving_by(resolver_for("evil.test", METADATA))
    });
    let output = rig.fetch(&format!("http://evil.test:{port}/"));
    assert_eq!(code(&output), Some(ErrorCode::BlockedHost));
    assert!(server.requests().is_empty());
}

#[test]
fn one_blocked_address_among_several_blocks_the_name() {
    let server = serve([ok("text/plain", "never")]);
    let port = server.url().rsplit(':').next().unwrap().to_owned();
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None).resolving_by(Arc::new(|_, port| {
            Ok(vec![
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                SocketAddr::new(METADATA, port),
            ])
        }))
    });
    let output = rig.fetch(&format!("http://mixed.test:{port}/"));
    assert_eq!(code(&output), Some(ErrorCode::BlockedHost));
    assert!(server.requests().is_empty());
}

#[test]
fn a_redirect_to_a_name_that_resolves_to_a_blocked_address_is_blocked() {
    // `docs/tools.md`, "Web fetch and web search": every resolved redirect address is checked.
    let server = serve([
        redirect(302, "http://evil.test:9/"),
        ok("text/plain", "never"),
    ]);
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None)
            .resolving_by(resolver_for("evil.test", METADATA))
    });
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::BlockedHost));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_name_is_resolved_once_a_hop_so_a_second_answer_cannot_swap_the_address() {
    let server = serve([ok("text/plain", "x")]);
    let port = server.url().rsplit(':').next().unwrap().to_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None).resolving_by(Arc::new(move |_, port| {
            // The first answer passes; any later lookup would be the
            // metadata address.
            let ip = if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else {
                METADATA
            };
            Ok(vec![SocketAddr::new(ip, port)])
        }))
    });
    let output = rig.fetch(&format!("http://rebind.test:{port}/"));
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn loopback_and_internal_names_are_allowed() {
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None)
            .resolving_by(resolver_for("nothing", METADATA))
    });
    for host in ["intranet.test", "localhost", "127.0.0.1"] {
        let server = serve([ok("text/plain", "y")]);
        let output = rig.fetch(&format!("http://{host}:{}/", port_of(&server)));
        assert_eq!(code(&output), None, "{host}: {}", fakes::text_of(&output));
    }
}

#[test]
fn a_failed_lookup_is_connection_failed() {
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None)
            .resolving_by(Arc::new(|_, _| Err(std::io::Error::other("no such name"))))
    });
    let output = rig.fetch("http://nowhere.test/");
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
    assert!(
        fakes::text_of(&output).contains("no such name"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn a_lookup_with_no_address_is_connection_failed() {
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(None)
            .resolving_by(Arc::new(|_, _| Ok(Vec::new())))
    });
    let output = rig.fetch("http://empty.test/");
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
}

#[test]
fn a_fetch_without_a_sink_stays_silent_but_still_fetches() {
    let server = serve([ok("text/plain; charset=utf-8", "hello")]);
    let dir = TempDir::new("fiber-web-fetch-silent");
    let clock = FakeClock::new();
    let tool = WebFetch::new(dir.path().join("artifacts"), clock.clone()).with_proxy(None);
    let output = tool.run(
        &arguments(&format!("{}/page", server.url())),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
}

#[test]
fn a_blocked_address_writes_no_line() {
    let rig = Rig::new();
    let output = rig.fetch("http://169.254.169.254/");
    assert_eq!(code(&output), Some(ErrorCode::BlockedHost));
    assert!(rig.lines().is_empty());
}

#[test]
fn an_unresolved_name_writes_no_line() {
    let rig = Rig::new().with(|tool| {
        tool.resolving_by(Arc::new(|_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no such name",
            ))
        }))
    });
    let output = rig.fetch("http://missing.test/");
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
    assert!(rig.lines().is_empty());
}

#[test]
fn a_name_with_no_address_writes_no_line() {
    let rig = Rig::new().with(|tool| tool.resolving_by(Arc::new(|_, _| Ok(Vec::new()))));
    let output = rig.fetch("http://empty.test/");
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
    assert!(rig.lines().is_empty());
}

#[test]
fn a_call_cancelled_before_it_starts_writes_no_line() {
    let server = serve([ok("text/plain", "never")]);
    let rig = Rig::new();
    let cancel = CancelToken::new();
    cancel.cancel();
    let output = rig
        .tool
        .run(&arguments(&server.url()), &cancel, &Recorder::default());
    assert_eq!(fakes::text_of(&output), "Cancelled and stopped.\n");
    assert!(server.requests().is_empty());
    assert!(rig.lines().is_empty());
}

#[test]
fn a_refused_connection_is_connection_failed() {
    let output = Rig::new().fetch(&format!("{}/", fakes::refused::url()));
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
}

#[test]
fn a_tls_handshake_failure_is_tls_failed() {
    let origin = fakes::TlsAlertOrigin::start().unwrap();
    let output = Rig::new().fetch(&origin.url());
    assert_eq!(
        code(&output),
        Some(ErrorCode::TlsFailed),
        "{}",
        fakes::text_of(&output)
    );
    assert!(
        fakes::text_of(&output).starts_with("could not fetch "),
        "{}",
        fakes::text_of(&output)
    );
    assert!(
        origin.await_alert(Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the origin wrote its alert"
    );
    origin.finish(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_refused_connection_writes_a_line_without_a_response() {
    let rig = Rig::new();
    let output = rig.fetch(&format!("{}/", fakes::refused::url()));
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": a failure after the send but before a response head writes one line, without status or headers_ms.
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert_fixed(line);
    assert_eq!(line.status, None);
    assert_eq!(line.headers_ms, None);
    assert_eq!(line.response_bytes, 0);
}

#[test]
fn an_error_status_keeps_its_status_and_prefix_bytes() {
    let server = serve([Response::status(403, "forbidden")]);
    let rig = Rig::new();
    let output = rig.fetch(&server.url());
    assert_eq!(
        code(&output),
        Some(ErrorCode::HttpError),
        "{}",
        fakes::text_of(&output)
    );
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": a refusal keeps the status and the bytes consumed.
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert_fixed(line);
    assert_eq!(line.status, Some(403));
    assert_eq!(
        line.response_bytes,
        u64::try_from("forbidden".len()).unwrap()
    );
    assert!(line.headers_ms.is_some());
    assert!(line.headers_ms.unwrap() <= line.total_ms);
}

#[test]
fn a_dropped_connection_is_connection_failed() {
    let server = serve([Response::drop_connection()]);
    let output = Rig::new().fetch(&server.url());
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
}

/// Runs a held fetch: the server holds every response, the fetch starts, and
/// the watcher parks at `origin + deadline`.
fn held(rig: &Rig, server: &ProviderServer, url: &str, deadline: Duration) -> Call {
    server.hold();
    let call = rig.start(url);
    assert!(
        rig.clock.await_parked(
            rig.clock.origin() + deadline,
            fakes::Deadline::after(SIGNAL)
        ),
        "the watcher waits for the deadline"
    );
    call
}

#[test]
fn a_request_that_takes_over_sixty_seconds_times_out() {
    let server = serve([ok("text/plain", "late")]);
    let rig = Rig::new();
    let call = held(&rig, &server, &server.url(), Duration::from_secs(60));
    assert!(
        server.await_requests(1, Deadline::after(SIGNAL)),
        "the request is in flight"
    );
    rig.clock.advance_when_parked(
        Some(rig.clock.origin() + Duration::from_secs(60)),
        None,
        Duration::from_secs(60),
        &Deadline::after(SIGNAL),
    );
    let output = call.wait();
    assert_eq!(code(&output), Some(ErrorCode::Timeout));
    assert!(
        fakes::text_of(&output).contains("the request took over 60 seconds"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn a_request_one_second_short_of_sixty_is_still_waiting() {
    let server = serve([ok("text/plain", "late")]);
    let rig = Rig::new();
    let call = held(&rig, &server, &server.url(), Duration::from_secs(60));
    assert!(server.await_requests(1, Deadline::after(SIGNAL)));
    let mark = rig.clock.advance_when_parked(
        Some(rig.clock.origin() + Duration::from_secs(60)),
        None,
        Duration::from_secs(59),
        &Deadline::after(SIGNAL),
    );
    assert!(
        rig.clock.await_parked_since(
            &mark,
            Some(rig.clock.origin() + Duration::from_secs(60)),
            fakes::Deadline::after(SIGNAL)
        ),
        "the watcher waits again a second before its deadline"
    );
    assert!(
        call.rx.try_recv().is_err(),
        "the fetch ended a second before its deadline"
    );
    server.release();
    let output = call.wait();
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
}

/// A response that sends its head and the first bytes of a 100-byte body,
/// then holds the connection until the client closes it: the body read
/// blocks past the headers.
fn stall() -> Response {
    Response::stall(200, b"partial".to_vec(), 100).header("content-type", "text/plain")
}

#[test]
fn a_deadline_that_passes_while_the_body_is_read_times_out() {
    let server = serve([stall()]);
    let rig = Rig::new();
    let call = rig.start(&server.url());
    assert!(rig.clock.await_parked(
        rig.clock.origin() + Duration::from_secs(60),
        fakes::Deadline::after(SIGNAL)
    ));
    // Past headers: the partial body is what the read is blocked on.
    assert!(
        server.await_partial(1, Deadline::after(SIGNAL)),
        "the partial response was sent"
    );
    rig.clock.advance_when_parked(
        Some(rig.clock.origin() + Duration::from_secs(60)),
        None,
        Duration::from_secs(60),
        &Deadline::after(SIGNAL),
    );
    let output = call.wait();
    assert_eq!(
        code(&output),
        Some(ErrorCode::Timeout),
        "{}",
        fakes::text_of(&output)
    );
    assert!(
        server.await_closed(1, Deadline::after(SIGNAL)),
        "the fetch closed the socket"
    );
}

#[test]
fn a_cancel_while_the_body_is_read_stops_the_call() {
    let server = serve([stall()]);
    let rig = Rig::new();
    let call = rig.start(&server.url());
    assert!(rig.clock.await_parked(
        rig.clock.origin() + Duration::from_secs(60),
        fakes::Deadline::after(SIGNAL)
    ));
    assert!(
        server.await_partial(1, Deadline::after(SIGNAL)),
        "the partial response was sent"
    );
    call.cancel.cancel();
    let output = call.wait();
    assert_eq!(code(&output), None);
    assert_eq!(fakes::text_of(&output), "Cancelled and stopped.\n");
    assert!(
        server.await_closed(1, Deadline::after(SIGNAL)),
        "the fetch closed the socket"
    );
}

/// Waits until the client's body reads total at least `bytes`: the cancel or
/// deadline below must land after the client read the prefix, not merely
/// after the server sent it.
#[track_caller]
fn wait_for_body(rx: &Receiver<u64>, bytes: usize, what: &str) {
    let wanted = u64::try_from(bytes).unwrap();
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let mut read = 0;
    while read < wanted {
        read = deadline.recv(rx).unwrap_or_else(|_| panic!("{what}"));
    }
}

#[test]
fn a_deadline_while_the_body_is_read_keeps_status_and_partial_bytes() {
    let server = serve([stall()]);
    let (headers_tx, headers_rx) = mpsc::channel();
    let (progress_tx, progress_rx) = mpsc::channel();
    let rig = Rig::new().with(|tool| {
        tool.signaling_headers_received(headers_tx)
            .signaling_body_progress(progress_tx)
    });
    let call = rig.start(&server.url());
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&headers_rx)
        .expect("the client received response headers");
    assert!(rig.clock.await_parked(
        rig.clock.origin() + Duration::from_secs(60),
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    // Past headers: the partial body is what the read is blocked on.
    assert!(
        server.await_partial(1, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the partial response was sent"
    );
    // The client has read the 7-byte prefix before the clock advances.
    wait_for_body(
        &progress_rx,
        b"partial".len(),
        "the client reads the 7-byte prefix before the deadline",
    );
    rig.clock.advance_when_parked(
        Some(rig.clock.origin() + Duration::from_secs(60)),
        None,
        Duration::from_secs(60),
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    let output = call.wait();
    assert_eq!(
        code(&output),
        Some(ErrorCode::Timeout),
        "{}",
        fakes::text_of(&output)
    );
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": a body read that fails keeps the status, the headers and the bytes read.
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert_fixed(line);
    assert_eq!(line.status, Some(200));
    assert!(line.headers_ms.is_some());
    assert_eq!(
        line.response_bytes,
        u64::try_from(b"partial".len()).unwrap()
    );
}

#[test]
fn a_cancel_while_the_body_is_read_keeps_status_and_partial_bytes() {
    let server = serve([stall()]);
    let (headers_tx, headers_rx) = mpsc::channel();
    let (progress_tx, progress_rx) = mpsc::channel();
    let rig = Rig::new().with(|tool| {
        tool.signaling_headers_received(headers_tx)
            .signaling_body_progress(progress_tx)
    });
    let call = rig.start(&server.url());
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&headers_rx)
        .expect("the client received response headers");
    assert!(rig.clock.await_parked(
        rig.clock.origin() + Duration::from_secs(60),
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    assert!(
        server.await_partial(1, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the partial response was sent"
    );
    // The client has read the 7-byte prefix before the cancel lands.
    wait_for_body(
        &progress_rx,
        b"partial".len(),
        "the client reads the 7-byte prefix before the cancel",
    );
    call.cancel.cancel();
    let output = call.wait();
    assert_eq!(code(&output), None);
    assert_eq!(fakes::text_of(&output), "Cancelled and stopped.\n");
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": a body read that fails keeps the status, the headers and the bytes read.
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert_fixed(line);
    assert_eq!(line.status, Some(200));
    assert!(line.headers_ms.is_some());
    assert_eq!(
        line.response_bytes,
        u64::try_from(b"partial".len()).unwrap()
    );
}

#[test]
fn a_stop_after_a_full_body_read_keeps_the_completed_line() {
    use crate::web_fetch::http::{Ended, Get, Limit, Observe, Stop, guarded};
    let server = serve([ok("text/plain; charset=utf-8", "hello")]);
    let port: u16 = server.url().rsplit(':').next().unwrap().parse().unwrap();
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let uri: ureq::http::Uri = format!("{}/", server.url()).parse().unwrap();
    let rig = Rig::new();
    let clock: Arc<dyn contract::clock::Clock> = rig.clock.clone();
    let cancel = CancelToken::new();
    let deadline = rig.clock.origin() + Duration::from_secs(60);
    let result = guarded(&clock, &cancel, deadline, Limit::Request, |hop| {
        let request = Get {
            uri: &uri,
            pinned: Some(&[address]),
            proxy: None,
            observe: Some(Observe {
                debug: Arc::clone(&rig.lines) as Arc<dyn DebugLog>,
                clock: Arc::clone(&clock),
                headers_received: None,
                body_progress: None,
            }),
        };
        hop.get(&request, |head, body| {
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes)?;
            assert_eq!(head.status, 200);
            cancel.cancel();
            Ok(bytes.len())
        })
        .map_err(|_| ())
    });
    assert!(matches!(result, Err(Ended::Stopped(Stop::Cancelled))));
    let lines = rig.lines();
    // `docs/state.md`, "What each part holds": a body read that fails keeps the status, the headers and the bytes read.
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert_fixed(line);
    assert_eq!(line.status, Some(200));
    assert_eq!(line.response_bytes, u64::try_from("hello".len()).unwrap());
    assert!(line.headers_ms.is_some());
}

#[test]
fn a_cancel_during_a_held_response_returns_promptly_and_says_it_stopped() {
    let server = serve([ok("text/plain", "late")]);
    let rig = Rig::new();
    let call = held(&rig, &server, &server.url(), Duration::from_secs(60));
    assert!(server.await_requests(1, Deadline::after(SIGNAL)));
    call.cancel.cancel();
    let output = call.wait();
    assert_eq!(code(&output), None);
    assert_eq!(fakes::text_of(&output), "Cancelled and stopped.\n");
}

#[test]
fn a_call_cancelled_before_it_starts_sends_nothing() {
    let server = serve([ok("text/plain", "never")]);
    let rig = Rig::new();
    let cancel = CancelToken::new();
    cancel.cancel();
    let output = rig
        .tool
        .run(&arguments(&server.url()), &cancel, &Recorder::default());
    assert_eq!(fakes::text_of(&output), "Cancelled and stopped.\n");
    assert!(server.requests().is_empty());
}

#[test]
fn the_whole_fetch_times_out_after_five_minutes_whatever_each_hop_has_left() {
    for hop in [55u64, 48u64] {
        let hops = 5usize;
        let script: Vec<_> = (1..=hops)
            .map(|n| redirect(302, &format!("/{n}")))
            .collect();
        let server = serve(script.into_iter().chain([ok("text/plain", "never")]));
        let rig = Rig::new();
        server.hold();
        let call = rig.start(&format!("{}/0", server.url()));
        let origin = rig.clock.origin();
        let mut now = 0u64;
        // Each hop is held short of its own 60-second deadline.
        for n in 1..=hops {
            if n > 1 {
                assert!(
                    server.await_requests(n, Deadline::after(SIGNAL)),
                    "hop {n} is in flight"
                );
            }
            rig.clock.advance_when_parked(
                Some(origin + Duration::from_secs(now + 60)),
                None,
                Duration::from_secs(hop),
                &Deadline::after(SIGNAL),
            );
            now += hop;
            server.release_one();
        }
        // The sixth hop starts at `now`, so its own deadline would be
        // `now + 60`; the fetch's 300 s is the earlier one.
        assert_eq!(now, 5 * hop);
        assert!(
            server.await_requests(6, Deadline::after(SIGNAL)),
            "the sixth hop is in flight"
        );
        rig.clock.advance_when_parked(
            Some(origin + Duration::from_secs(300)),
            None,
            Duration::from_secs(300 - now),
            &Deadline::after(SIGNAL),
        );
        let output = call.wait();
        assert_eq!(code(&output), Some(ErrorCode::Timeout), "hop {hop}s");
        assert!(
            fakes::text_of(&output).contains("the fetch took over 5 minutes"),
            "hop {hop}s: {}",
            fakes::text_of(&output)
        );
    }
}

#[test]
fn a_hop_whose_own_deadline_is_earlier_than_the_fetchs_is_a_request_timeout() {
    let server = serve([redirect(302, "/1"), ok("text/plain", "late")]);
    let rig = Rig::new();
    server.hold();
    let call = rig.start(&format!("{}/0", server.url()));
    let origin = rig.clock.origin();
    rig.clock.advance_when_parked(
        Some(origin + Duration::from_secs(60)),
        None,
        Duration::from_secs(40),
        &Deadline::after(SIGNAL),
    );
    server.release_one();
    assert!(
        server.await_requests(2, Deadline::after(SIGNAL)),
        "the second hop is in flight"
    );
    rig.clock.advance_when_parked(
        Some(origin + Duration::from_secs(100)),
        None,
        Duration::from_secs(60),
        &Deadline::after(SIGNAL),
    );
    let output = call.wait();
    assert!(
        fakes::text_of(&output).contains("the request took over 60 seconds"),
        "{}",
        fakes::text_of(&output)
    );
}

/// A proxy value pointing at `proxy`, bypassing nothing.
fn proxy_through(proxy: &ConnectProxy) -> ureq::Proxy {
    ureq::Proxy::builder(ureq::ProxyProtocol::Http)
        .host("127.0.0.1")
        .port(proxy.port())
        .build()
        .unwrap()
}

fn port_of(server: &ProviderServer) -> String {
    server.url().rsplit(':').next().unwrap().to_owned()
}

#[test]
fn a_fetch_through_a_proxy_tunnels_through_it() {
    let server = serve([ok("text/plain", "via proxy")]);
    let proxy = ConnectProxy::start().unwrap();
    let rig = Rig::new().with(|tool| tool.with_proxy(Some(proxy_through(&proxy))));
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    assert!(fakes::text_of(&output).ends_with("via proxy"));
    assert!(proxy.await_connects(1, Deadline::after(SIGNAL)));
    assert_eq!(
        proxy.connects(),
        [format!("127.0.0.1:{}", port_of(&server))]
    );
}

#[test]
fn a_host_past_no_proxy_bypasses_the_proxy() {
    let server = serve([ok("text/plain", "direct")]);
    let proxy = ConnectProxy::start().unwrap();
    let bypass = ureq::Proxy::builder(ureq::ProxyProtocol::Http)
        .host("127.0.0.1")
        .port(proxy.port())
        .no_proxy("127.0.0.1")
        .build()
        .unwrap();
    let rig = Rig::new().with(|tool| tool.with_proxy(Some(bypass)));
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    assert!(proxy.connects().is_empty());
}

#[test]
fn a_blocked_address_is_refused_even_through_a_proxy() {
    let server = serve([ok("text/plain", "never")]);
    let proxy = ConnectProxy::start().unwrap();
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(Some(proxy_through(&proxy)))
            .resolving_by(resolver_for("evil.test", METADATA))
    });
    let output = rig.fetch(&format!("http://evil.test:{}/", port_of(&server)));
    assert_eq!(code(&output), Some(ErrorCode::BlockedHost));
    assert!(proxy.connects().is_empty());
}

#[test]
fn a_redirect_to_a_blocked_name_is_refused_through_a_proxy() {
    let server = serve([
        redirect(302, "http://evil.test:9/"),
        ok("text/plain", "never"),
    ]);
    let proxy = ConnectProxy::start().unwrap();
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(Some(proxy_through(&proxy)))
            .resolving_by(resolver_for("evil.test", METADATA))
    });
    let target = format!("localhost:{}", port_of(&server));
    let output = rig.fetch(&format!("http://{target}/"));
    assert_eq!(code(&output), Some(ErrorCode::BlockedHost));
    assert_eq!(proxy.connects(), [target]);
}

#[test]
fn the_metadata_name_is_refused_through_a_proxy_resolving_or_not() {
    for resolves in [true, false] {
        let proxy = ConnectProxy::start().unwrap();
        let rig = Rig::new().with(|tool| {
            tool.with_proxy(Some(proxy_through(&proxy)))
                .resolving_by(Arc::new(move |_, port| {
                    if resolves {
                        Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
                    } else {
                        Err(std::io::Error::other("no local name"))
                    }
                }))
        });
        let output = rig.fetch("http://metadata.google.internal/");
        assert_eq!(code(&output), Some(ErrorCode::BlockedHost), "{resolves}");
        assert!(proxy.connects().is_empty(), "{resolves}");
    }
}

#[test]
fn a_name_only_the_proxy_can_resolve_is_not_refused() {
    let server = serve([ok("text/plain", "resolved by the proxy")]);
    let proxy = ConnectProxy::start().unwrap();
    let rig = Rig::new().with(|tool| {
        tool.with_proxy(Some(proxy_through(&proxy)))
            .resolving_by(Arc::new(|_, _| Err(std::io::Error::other("no local name"))))
    });
    let target = format!("localhost:{}", port_of(&server));
    let output = rig.fetch(&format!("http://{target}/"));
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    assert_eq!(proxy.connects(), [target]);
}

#[test]
fn the_effects_are_network_and_irreversible_with_the_url_as_parsed() {
    let tool = Rig::new().tool;
    let effects = tool.effects(&arguments("HTTPS://Example.com#top")).unwrap();
    assert_eq!(effects.declared.effects, vec![Effect::Network]);
    assert!(!effects.declared.reversible);
    assert_eq!(effects.declared.paths, None);
    assert_eq!(effects.subject.as_deref(), Some("https://example.com/"));
    assert_eq!(effects.prefix.as_deref(), Some("https://example.com/"));
    assert_eq!(effects.hosts, Some(vec!["https://example.com/".into()]));
    let effects = tool
        .effects(&arguments("http://localhost:8080/a/b?x=1"))
        .unwrap();
    assert_eq!(
        effects.subject.as_deref(),
        Some("http://localhost:8080/a/b?x=1")
    );
    assert_eq!(effects.prefix.as_deref(), Some("http://localhost:8080/"));
    assert_eq!(effects.hosts, Some(vec!["http://localhost:8080/".into()]));
    let effects = tool
        .effects(&arguments("http://user@localhost:8080/a?x=1"))
        .unwrap();
    assert_eq!(effects.hosts, Some(vec!["http://localhost:8080/".into()]));
}

#[test]
fn a_url_the_effects_cannot_parse_is_an_arguments_error() {
    let tool = Rig::new().tool;
    for url in ["example.com", "ftp://example.com/", "http://"] {
        assert!(
            matches!(
                tool.effects(&arguments(url)),
                Err(EffectsError::Arguments(_))
            ),
            "{url}"
        );
    }
}

#[test]
fn web_fetch_has_no_guidelines() {
    assert!(Rig::new().tool.guidelines().is_none());
}

fn kind_name(content_type: &str) -> &'static str {
    match kind_of(content_type) {
        Kind::Markdown => "markdown",
        Kind::Text => "text",
        Kind::Saved(extension) => extension,
        Kind::Unsupported => "unsupported",
    }
}

#[test]
fn a_content_type_is_classified_by_its_media_type_alone() {
    for (content_type, expected) in [
        ("text/html", "markdown"),
        ("TEXT/HTML; charset=UTF-8", "markdown"),
        ("  text/html  ;charset=x", "markdown"),
        ("application/xhtml+xml", "markdown"),
        ("text/plain", "text"),
        ("text/markdown; variant=GFM", "text"),
        ("text/x-anything", "text"),
        ("application/json", "text"),
        ("Application/JSON;charset=utf-8", "text"),
        ("application/xml", "text"),
        ("application/vnd.api+json", "text"),
        ("application/rss+xml", "text"),
        ("image/svg+xml", "text"),
        ("application/pdf", "pdf"),
        ("application/PDF ; x=y", "pdf"),
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/gif", "gif"),
        ("image/webp", "webp"),
        ("application/octet-stream", "unsupported"),
        ("application/zip", "unsupported"),
        ("image/bmp", "unsupported"),
        ("video/mp4", "unsupported"),
        ("audio/mpeg", "unsupported"),
        ("font/woff2", "unsupported"),
        ("video/vnd+json", "unsupported"),
        ("image/x+json", "unsupported"),
        ("model/x+xml", "unsupported"),
        ("application/json-seq", "unsupported"),
        ("textual/plain", "unsupported"),
        ("", "unsupported"),
        (";text/plain", "unsupported"),
    ] {
        assert_eq!(kind_name(content_type), expected, "{content_type:?}");
    }
}

#[test]
fn the_requests_carry_no_body_and_a_get() {
    let server = serve([ok("text/plain", "x")]);
    Rig::new().fetch(&server.url());
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert!(requests[0].body.is_empty());
}

/// A writer that, after its first write, says so on `wrote` and waits for
/// `release` before returning: the read is held inside the download.
struct HoldsFirst {
    file: fs::File,
    first: bool,
    wrote: mpsc::Sender<()>,
    release: Arc<std::sync::Mutex<Receiver<()>>>,
}

impl std::io::Write for HoldsFirst {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.file.write(bytes)?;
        if std::mem::take(&mut self.first) {
            // The test may have stopped waiting.
            match self.wrote.send(()) {
                Ok(()) | Err(_) => {}
            }
            let release = self.release.lock().unwrap();
            // A test that never releases fails on its own deadline.
            match release.recv() {
                Ok(()) | Err(_) => {}
            }
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// A fetch of a stalled 64 KiB-prefix HTML body whose artifact's first
/// write holds the read until the test releases it.
struct HeldDownload {
    rig: Rig,
    server: ProviderServer,
    url: String,
    call: Call,
    prefix: Vec<u8>,
    release: mpsc::Sender<()>,
}

#[track_caller]
fn held_download() -> HeldDownload {
    let prefix = "<p>held</p>".repeat(64 * 1024 / 11).into_bytes();
    let server =
        serve([Response::stall(200, prefix.clone(), 2 * prefix.len())
            .header("content-type", "text/html")]);
    let url = format!("{}/page", server.url());
    let (wrote_tx, wrote) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let rig = Rig::new().with(move |tool| {
        tool.writing_artifacts_through(Arc::new(move |file| {
            Box::new(HoldsFirst {
                file,
                first: true,
                wrote: wrote_tx.clone(),
                release: Arc::clone(&release_rx),
            })
        }))
    });
    let call = rig.start(&url);
    Deadline::after(SIGNAL)
        .recv(&wrote)
        .expect("the first piece is written within its deadline");
    let saved: Vec<_> = fs::read_dir(rig.artifacts())
        .unwrap()
        .map(|entry| fs::read(entry.unwrap().path()).unwrap())
        .collect();
    assert_eq!(saved.len(), 1, "one artifact exists");
    assert!(
        !saved[0].is_empty() && prefix.starts_with(&saved[0]),
        "the artifact holds the start of the page"
    );
    HeldDownload {
        rig,
        server,
        url,
        call,
        prefix,
        release,
    }
}

#[test]
fn a_cancel_while_the_download_is_saved_leaves_no_file() {
    let held = held_download();
    held.call.cancel.cancel();
    held.release.send(()).unwrap();
    let output = held.call.wait();
    assert_eq!(fakes::text_of(&output), "Cancelled and stopped.\n");
    assert!(no_file_in(&held.rig), "the partial artifact is removed");
    assert!(held.prefix.len() > 60 * 1024);
    drop(held.server);
}

#[test]
fn a_deadline_while_the_download_is_saved_leaves_no_file() {
    let held = held_download();
    held.rig.clock.advance_when_parked(
        Some(held.rig.clock.origin() + Duration::from_secs(60)),
        None,
        Duration::from_secs(60),
        &Deadline::after(SIGNAL),
    );
    held.release.send(()).unwrap();
    let output = held.call.wait();
    assert_eq!(code(&output), Some(ErrorCode::Timeout));
    assert_eq!(
        fakes::text_of(&output),
        format!("{}: the request took over 60 seconds.\n", held.url)
    );
    assert!(no_file_in(&held.rig), "the partial artifact is removed");
}

/// Holds write two until the test releases it, after the stop has landed.
/// Write one and every write after two never block. A dropped release
/// sender releases a held write with an error, so the fetch ends when the
/// test stops waiting.
struct HoldsOnSecondArtifactWrite {
    file: fs::File,
    writes: Arc<AtomicUsize>,
    second_write: mpsc::Sender<()>,
    release: Arc<Mutex<Receiver<()>>>,
}

impl std::io::Write for HoldsOnSecondArtifactWrite {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let number = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
        self.file.write_all(bytes)?;
        if number == 2 {
            self.second_write.send(()).map_err(std::io::Error::other)?;
            self.release
                .lock()
                .unwrap()
                .recv()
                .map_err(std::io::Error::other)?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Holds the fetch watcher before its clock check until the test releases
/// it, so the test can order the clock advance against the stop. Only the
/// watcher's first check holds, and only on the watcher thread; every other
/// check answers the inner signal. A dropped release
/// sender releases the hold with an error, so the fetch ends when the test
/// stops waiting.
struct HoldsWatcher {
    inner: CancelToken,
    armed: AtomicBool,
    held: mpsc::Sender<()>,
    release: Mutex<Receiver<()>>,
}

impl Cancel for HoldsWatcher {
    fn is_cancelled(&self) -> bool {
        if thread::current().name() == Some("web-fetch-watch")
            && self.armed.swap(false, Ordering::SeqCst)
        {
            // The send fails only when the test stopped waiting; the
            // receive fails when the test dropped its sender by panicking.
            // Either way the hold ends and the watcher moves on.
            match self.held.send(()) {
                Ok(()) | Err(_) => {}
            }
            match self.release.lock().unwrap().recv() {
                Ok(()) | Err(_) => {}
            }
        }
        self.inner.is_cancelled()
    }

    fn subscribe(&self, waker: Weak<dyn Wake>) {
        self.inner.subscribe(waker);
    }
}

#[test]
fn a_quadratic_tag_times_out_after_two_artifact_writes_and_leaves_no_file() {
    // Only the first three download pieces are ever built or sent; the
    // announced total stays under the download cap so the fetch streams
    // instead of refusing up front.
    let mut page = String::with_capacity(3 * DOWNLOAD_PIECE);
    page.push_str("<a");
    for n in 0..1_000_000u32 {
        page.push_str(&format!(" a{n}"));
        if page.len() >= 3 * DOWNLOAD_PIECE {
            break;
        }
    }
    page.truncate(3 * DOWNLOAD_PIECE);
    let announced = TEN_MIB - 1024;

    let bytes = page.into_bytes();
    let server =
        serve([Response::stall(200, bytes, announced)
            .header("content-type", "text/html; charset=utf-8")]);
    let rig = Rig::new();
    let writes = Arc::new(AtomicUsize::new(0));
    let observed_writes = Arc::clone(&writes);
    let (second_write, second_write_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let rig = rig.with(move |tool| {
        tool.writing_artifacts_through(Arc::new(move |file| {
            Box::new(HoldsOnSecondArtifactWrite {
                file,
                writes: Arc::clone(&observed_writes),
                second_write: second_write.clone(),
                release: Arc::clone(&release_rx),
            }) as Box<dyn std::io::Write + Send>
        }))
    });
    let url = format!("{}/page", server.url());
    let (held, held_rx) = mpsc::channel();
    let (hold_release, hold_release_rx) = mpsc::channel();
    let watcher = Arc::new(HoldsWatcher {
        inner: CancelToken::new(),
        armed: AtomicBool::new(true),
        held,
        release: Mutex::new(hold_release_rx),
    });
    let tool = Arc::clone(&rig.tool);
    let args = arguments(&url);
    let watcher_on_thread = Arc::clone(&watcher);
    let (done, rx) = mpsc::channel();
    thread::spawn(move || {
        let output = tool.run(&args, &*watcher_on_thread, &Recorder::default());
        // The test may have stopped waiting.
        match done.send(output) {
            Ok(()) | Err(_) => {}
        }
    });
    Deadline::after(WITHIN)
        .recv(&second_write_rx)
        .expect("the artifact writer reaches piece two");
    assert!(
        server.await_partial(1, Deadline::after(WITHIN)),
        "the server sends piece three before the timeout"
    );
    Deadline::after(WITHIN)
        .recv(&held_rx)
        .expect("the watcher holds before its clock check");
    // No code under test waits on the clock here; the watcher is held in its first cancel check, before its clock check, so it has not parked (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    rig.clock.advance(Duration::from_secs(61));
    hold_release.send(()).expect("the held watcher is released");
    assert!(
        server.await_closed(1, Deadline::after(WITHIN)),
        "the fetch closed the socket after the stop landed"
    );
    release
        .send(())
        .expect("piece two is released after the stop landed");
    let output = Deadline::after(WITHIN)
        .recv(&rx)
        .expect("the fetch finishes within its deadline");
    assert_eq!(code(&output), Some(ErrorCode::Timeout));
    assert_eq!(
        writes.load(Ordering::SeqCst),
        2,
        "the stopped fetch saves no piece after the request window"
    );
    assert!(no_file_in(&rig), "the timed-out artifact is removed");
}

/// A head for an HTML page read straight from memory.
fn html_head() -> Head {
    Head {
        status: 200,
        content_type: Some("text/html".to_owned()),
        content_encoding: None,
        location: None,
        content_length: None,
    }
}

#[test]
fn a_cancel_that_lands_after_the_read_finished_still_leaves_no_file() {
    use crate::web_fetch::http::{Ended, Limit, Stop, guarded};
    let rig = Rig::new();
    let clock: Arc<dyn contract::clock::Clock> = rig.clock.clone();
    let cancel = CancelToken::new();
    let deadline = rig.clock.origin() + Duration::from_secs(60);
    let result = guarded(&clock, &cancel, deadline, Limit::Request, |_hop| {
        let reply = rig
            .tool
            .read_reply(html_head(), &mut &b"<p>whole</p>"[..], &|| false);
        assert_eq!(fs::read_dir(rig.artifacts()).unwrap().count(), 1);
        cancel.cancel();
        reply.map_err(|_| ())
    });
    assert!(matches!(result, Err(Ended::Stopped(Stop::Cancelled))));
    assert!(no_file_in(&rig), "the finished artifact is removed");
}

#[test]
fn a_deadline_that_passes_after_the_read_finished_still_leaves_no_file() {
    use crate::web_fetch::http::{Ended, Limit, Stop, guarded};
    let rig = Rig::new();
    let clock: Arc<dyn contract::clock::Clock> = rig.clock.clone();
    let cancel = CancelToken::new();
    let deadline = rig.clock.origin() + Duration::from_secs(60);
    let result = guarded(&clock, &cancel, deadline, Limit::Request, |_hop| {
        let reply = rig
            .tool
            .read_reply(html_head(), &mut &b"<p>whole</p>"[..], &|| false);
        assert_eq!(fs::read_dir(rig.artifacts()).unwrap().count(), 1);
        rig.clock.advance_when_parked(
            Some(deadline),
            None,
            Duration::from_secs(60),
            &Deadline::after(SIGNAL),
        );
        reply.map_err(|_| ())
    });
    assert!(matches!(
        result,
        Err(Ended::Stopped(Stop::Timeout(Limit::Request)))
    ));
    assert!(no_file_in(&rig), "the finished artifact is removed");
}

#[test]
fn an_html_download_of_exactly_ten_mib_succeeds() {
    let page = vec![b' '; TEN_MIB];
    let server = serve([ok("text/html", page.clone())]);
    let rig = Rig::new();
    let output = rig.fetch(&server.url());
    assert_eq!(code(&output), None, "{}", fakes::text_of(&output));
    let path = fakes::text_of(&output)
        .split_once("; raw page at ")
        .and_then(|(_, rest)| rest.split_once("\n\n"))
        .map(|(path, _)| path.to_owned())
        .unwrap();
    assert!(fs::read(path).unwrap() == page, "the page is saved whole");
}

fn too_large(url: &str) -> String {
    format!("{url} is larger than 10 MiB (10485760 bytes); nothing was kept.\n")
}

#[test]
fn an_html_download_one_byte_past_ten_mib_is_too_large_and_leaves_no_file() {
    let server = serve([ok("text/html", vec![b' '; TEN_MIB + 1])]);
    let url = format!("{}/page", server.url());
    let rig = Rig::new();
    let output = rig.fetch(&url);
    assert_eq!(code(&output), Some(ErrorCode::TooLarge));
    assert_eq!(fakes::text_of(&output), too_large(&url));
    assert!(no_file_in(&rig), "nothing was kept");
}

#[test]
fn an_html_body_cut_short_is_connection_failed_and_leaves_no_file() {
    let server = fakes::RawHttpServer::start(
        b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 100\r\n\r\n<p>abc",
    )
    .unwrap();
    let url = format!("{}/page", server.url());
    let rig = Rig::new();
    let output = rig.fetch(&url);
    assert!(
        server.await_replies(1, Deadline::after(SIGNAL)),
        "the server answered"
    );
    assert_eq!(code(&output), Some(ErrorCode::ConnectionFailed));
    assert_eq!(
        fakes::text_of(&output),
        format!("could not fetch {url}: Peer disconnected.\n")
    );
    assert!(no_file_in(&rig), "the partial artifact is removed");
}

#[test]
fn a_page_too_large_is_too_large_even_when_it_could_not_be_saved() {
    let server = serve([ok("text/html", vec![b' '; TEN_MIB + 1])]);
    let url = format!("{}/page", server.url());
    let rig = Rig::new().with(fills_up_after_a_mib);
    let output = rig.fetch(&url);
    assert_eq!(fakes::text_of(&output), too_large(&url));
    assert!(no_file_in(&rig), "the partial file is removed");
}

#[test]
fn a_page_too_large_is_too_large_even_when_its_directory_is_a_file() {
    let server = serve([ok("text/html", vec![b' '; TEN_MIB + 1])]);
    let url = format!("{}/page", server.url());
    let rig = Rig::new();
    fs::write(rig.artifacts(), "a file where the directory goes").unwrap();
    let output = rig.fetch(&url);
    assert_eq!(fakes::text_of(&output), too_large(&url));
}

#[test]
fn an_unsupported_download_is_counted_without_being_kept() {
    let server = serve([ok("application/octet-stream", vec![7u8; 4 << 20])]);
    let url = format!("{}/page", server.url());
    let rig = Rig::new();
    let output = rig.fetch(&url);
    assert_eq!(code(&output), Some(ErrorCode::UnsupportedFile));
    assert_eq!(
        fakes::text_of(&output),
        format!(
            "{url} is `application/octet-stream`, which `web_fetch` cannot read ({} bytes).\n",
            4 << 20
        )
    );
    assert!(!rig.artifacts().exists(), "nothing is saved");
}

#[test]
fn a_saved_pages_receipt_leaves_out_read_when_it_is_off() {
    let server = serve([
        ok("image/png", "a"),
        ok("text/plain", "x\n\nSaved to y Read it with `read`.\n"),
    ]);
    let rig = Rig::new();
    let off = crate::test_off::Off(&["read"]);
    let call = |url: &str| {
        rig.tool.run_asking(
            &arguments(url),
            &CancelToken::new(),
            &Recorder::default(),
            &off,
        )
    };
    let saved = call(&server.url());
    let text = fakes::text_of(&saved);
    assert!(text.ends_with(" bytes).\n"), "{text}");
    // A page's own words stay.
    let page = fakes::text_of(&call(&server.url()));
    assert!(
        page.ends_with("\n\nx\n\nSaved to y Read it with `read`.\n"),
        "{page}"
    );
}
