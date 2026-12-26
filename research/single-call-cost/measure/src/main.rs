//! Sends one request three ways and times it: directly with no Fiber code,
//! through Fiber's crates in this process, and through the hub with a process
//! per call. See ../README.md.
//!
//!   measure serve WAIT_MS                                   the stand-in server
//!   measure timing FIBER WORK OUT.csv ROUNDS WAIT_MS        the three ways in turn
//!   measure memory FIBER WORK OUT.csv REPS WAIT_MS          memory while calls wait
//!   measure hub-start FIBER WORK OUT.csv REPS               the hub's own start
//!   measure inproc direct|library N URL AUDIO LOGS          used by `memory`

use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};
use single_call::now_ns;

type Res<T> = Result<T, Box<dyn Error>>;

const TEXT: &str = "The quick brown fox jumps over the lazy dog.";
/// 30 s of 16 kHz mono 16-bit WAV, about a short voice note.
const AUDIO_BYTES: usize = 960_044;
/// Nearly empty, to show memory without the audio held in it.
const TINY_BYTES: usize = 1_024;
const LEVELS: [usize; 3] = [1, 10, 50];
/// Bursts of one call per round, so one at a time gets enough runs.
const SINGLES: usize = 5;
/// The steps `single_call::run` and the hub stamp, in the order they happen.
const STAMPS: [&str; 11] = [
    "hub_got",
    "hub_spawned",
    "process_main",
    "call_enter",
    "log_open",
    "request_logged",
    "audio_read",
    "agent_built",
    "http_done",
    "result_logged",
    "hub_line",
];

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a[..] {
        ["serve", wait] => serve(Duration::from_millis(wait.parse()?)),
        ["timing", fiber, work, out, rounds, wait] => timing(
            Path::new(fiber),
            Path::new(work),
            out,
            rounds.parse()?,
            wait,
        ),
        ["memory", fiber, work, out, reps, wait] => {
            memory(Path::new(fiber), Path::new(work), out, reps.parse()?, wait)
        }
        ["hub-start", fiber, work, out, reps] => {
            hub_start(Path::new(fiber), Path::new(work), out, reps.parse()?)
        }
        ["inproc", way, n, url, audio, logs] => inproc(way, n.parse()?, url, audio, logs),
        _ => Err("see the usage at the top of src/main.rs".into()),
    }
}

// ---------------------------------------------------------------- the server

/// One thread per connection: takes the whole file, waits, answers.
fn serve(wait: Duration) -> Res<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    println!("http://{}/transcribe", listener.local_addr()?);
    for stream in listener.incoming() {
        let stream = stream?;
        thread::spawn(move || answer(stream, wait).unwrap_or(()));
    }
    Ok(())
}

fn answer(stream: TcpStream, wait: Duration) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut read = BufReader::with_capacity(64 * 1024, &stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if read.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    std::io::copy(&mut read.take(length), &mut std::io::sink())?;
    thread::sleep(wait);
    write!(
        &stream,
        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{TEXT}",
        TEXT.len()
    )
}

struct Server {
    child: Child,
    url: String,
}

impl Server {
    fn start(wait_ms: &str) -> Res<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["serve", wait_ms])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut url = String::new();
        BufReader::new(child.stdout.take().ok_or("no stdout")?).read_line(&mut url)?;
        Ok(Self {
            child,
            url: url.trim().to_owned(),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.child.kill().unwrap_or(());
        drop(self.child.wait());
    }
}

// ------------------------------------------------------------------- the hub

/// A running hub and one connection to it, shared by every call.
struct HubClient {
    child: Child,
    write: Mutex<UnixStream>,
    waiting: Arc<Mutex<HashMap<String, Sender<Value>>>>,
    /// From starting the hub to its hello.
    started_ns: u64,
}

impl HubClient {
    fn start(fiber: &Path, home: &Path) -> Res<Self> {
        fs::create_dir_all(home)?;
        let t0 = now_ns();
        let child = Command::new(fiber)
            .args(["hub", "serve"])
            .env("FIBER_HOME", home)
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let socket = home.join("run/hub");
        let stream = loop {
            match UnixStream::connect(&socket) {
                Ok(stream) => break stream,
                Err(_) if now_ns() - t0 > 20_000_000_000 => return Err("no hub in 20 s".into()),
                Err(_) => thread::sleep(Duration::from_micros(200)),
            }
        };
        let mut read = BufReader::new(stream.try_clone()?);
        let mut hello = String::new();
        read.read_line(&mut hello)?;
        let started_ns = now_ns() - t0;
        if !hello.contains("hub_hello") {
            return Err(format!("not a hello: {hello}").into());
        }
        let waiting: Arc<Mutex<HashMap<String, Sender<Value>>>> = Arc::default();
        let answers = Arc::clone(&waiting);
        thread::spawn(move || {
            for line in read.lines().map_while(Result::ok) {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let id = value["payload"]["command_id"].as_str().unwrap_or_default();
                if let Some(sender) = answers.lock().ok().and_then(|mut w| w.remove(id)) {
                    sender.send(value).unwrap_or(());
                }
            }
        });
        Ok(Self {
            child,
            write: Mutex::new(stream),
            waiting,
            started_ns,
        })
    }

    fn call(&self, args: Value) -> Result<Value, String> {
        let id = args["id"].as_str().unwrap_or_default().to_owned();
        let (sender, receiver): (_, Receiver<Value>) = channel();
        self.waiting
            .lock()
            .map_err(|e| e.to_string())?
            .insert(id.clone(), sender);
        let line = json!({"id": id, "command": "single_call", "args": args});
        writeln!(self.write.lock().map_err(|e| e.to_string())?, "{line}")
            .map_err(|e| e.to_string())?;
        let answer = receiver.recv().map_err(|e| e.to_string())?;
        if answer["kind"] != "command_accepted" {
            return Err(answer.to_string());
        }
        Ok(answer["payload"]["result"].clone())
    }
}

impl Drop for HubClient {
    fn drop(&mut self) {
        // Only the process this program started.
        self.child.kill().unwrap_or(());
        drop(self.child.wait());
    }
}

// ----------------------------------------------------------------- the ways

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Direct,
    Library,
    Hub,
}

const WAYS: [(Way, &str); 3] = [
    (Way::Direct, "direct"),
    (Way::Library, "library"),
    (Way::Hub, "hub"),
];

fn direct(url: &str, audio: &Path) -> Result<Value, String> {
    let body = fs::read(audio).map_err(|e| e.to_string())?;
    // A new agent, so a new connection, for each call, as the other two ways.
    let agent = ureq::Agent::new_with_defaults();
    let mut response = agent
        .post(url)
        .header("content-type", "audio/wav")
        .send(&body[..])
        .map_err(|e| e.to_string())?;
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    Ok(json!({ "text": text }))
}

struct Setup<'a> {
    url: &'a str,
    audio: PathBuf,
    logs: PathBuf,
    hub: Option<&'a HubClient>,
    probe: bool,
}

fn next_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("s_{:016x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

impl Setup<'_> {
    fn call(&self, way: Way, id: &str) -> Result<Value, String> {
        let value = match way {
            Way::Direct => direct(self.url, &self.audio),
            Way::Library => single_call::run(self.url, &self.audio, &self.logs, id),
            Way::Hub => {
                let mut args = json!({
                    "url": self.url, "audio": self.audio, "logs": self.logs, "id": id
                });
                if self.probe {
                    args["probe"] = json!(true);
                }
                self.hub.ok_or("no hub")?.call(args)
            }
        }?;
        if value["text"] == TEXT {
            Ok(value)
        } else {
            Err(format!("wrong text: {value}"))
        }
    }

    /// `n` calls at once: each call's start and end, and what it returned.
    fn burst(&self, way: Way, n: usize) -> Res<Vec<(u64, u64, Value)>> {
        let gate = Barrier::new(n);
        thread::scope(|scope| {
            let calls: Vec<_> = (0..n)
                .map(|_| {
                    let id = next_id();
                    let gate = &gate;
                    scope.spawn(move || {
                        gate.wait();
                        let start = now_ns();
                        let value = self.call(way, &id)?;
                        Ok::<_, String>((start, now_ns(), value))
                    })
                })
                .collect();
            calls
                .into_iter()
                .map(|call| Ok(call.join().map_err(|_| "a call panicked")??))
                .collect()
        })
    }
}

fn make_audio(work: &Path) -> Res<()> {
    fs::create_dir_all(work.join("logs"))?;
    // Not all zeros, though nothing here compresses it.
    let byte = |i: usize| u8::try_from(i * 31 % 251).unwrap_or(0);
    fs::write(
        work.join("audio.wav"),
        (0..AUDIO_BYTES).map(byte).collect::<Vec<_>>(),
    )?;
    fs::write(
        work.join("tiny.wav"),
        (0..TINY_BYTES).map(byte).collect::<Vec<_>>(),
    )?;
    Ok(())
}

fn load() -> String {
    let load = fs::read_to_string("/proc/loadavg").unwrap_or_default();
    load.split(' ').take(3).collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------- timing

fn timing(fiber: &Path, work: &Path, out: &str, rounds: usize, wait: &str) -> Res<()> {
    make_audio(work)?;
    let server = Server::start(wait)?;
    let hub = HubClient::start(fiber, &work.join("home"))?;
    let setup = Setup {
        url: &server.url,
        audio: work.join("audio.wav"),
        logs: work.join("logs"),
        hub: Some(&hub),
        probe: false,
    };
    let mut out = fs::File::create(out)?;
    writeln!(out, "round,at_once,way,total,{}", STAMPS.join(","))?;
    println!("load average at start: {}", load());
    // One call each way first, not recorded: the hub's first call waits for
    // its login-shell environment, and the library loads certificates once.
    for (way, name) in WAYS {
        let calls = setup.burst(way, 1)?;
        println!(
            "first call, {name}: {:.1} ms",
            (calls[0].1 - calls[0].0) as f64 / 1e6
        );
    }
    let bursts: Vec<usize> = std::iter::repeat_n(LEVELS[0], SINGLES)
        .chain(LEVELS.into_iter().skip(1))
        .collect();
    let mut turn = 0;
    for round in 0..rounds {
        for (nth, n) in bursts.iter().enumerate() {
            // Each burst starts with a different way.
            turn += 1;
            for step in 0..WAYS.len() {
                let (way, name) = WAYS[(turn + step) % WAYS.len()];
                for (start, end, value) in setup.burst(way, *n)? {
                    // Microseconds after the call began; empty where the way
                    // has no such step.
                    let us = |t: u64| ((t - start) / 1_000).to_string();
                    let stamps: Vec<String> = STAMPS
                        .iter()
                        .map(|s| value[*s].as_u64().map(us).unwrap_or_default())
                        .collect();
                    let round = round * bursts.len() + nth;
                    writeln!(out, "{round},{n},{name},{},{}", us(end), stamps.join(","))?;
                }
            }
        }
    }
    println!("load average at end: {}", load());
    Ok(())
}

// ------------------------------------------------------------------- memory

/// The kB fields of a process's `status`.
fn status(pid: u32) -> Map<String, Value> {
    fields(pid, "status")
}

/// `status` with the kB fields of `smaps_rollup`, which walks the page tables
/// and so checks it: `Rss`, `Pss`, `Anonymous`. `VmHWM` needs that check: it
/// can read lower than the memory a process has just been seen holding.
fn exact(pid: u32) -> Map<String, Value> {
    let mut all = status(pid);
    all.extend(fields(pid, "smaps_rollup"));
    all
}

fn fields(pid: u32, file: &str) -> Map<String, Value> {
    fs::read_to_string(format!("/proc/{pid}/{file}"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(':'))
        .filter_map(|(k, v)| {
            Some((
                k.to_owned(),
                v.split_whitespace().next()?.parse::<u64>().ok()?.into(),
            ))
        })
        .collect()
}

fn field(status: &Map<String, Value>, name: &str) -> u64 {
    status.get(name).and_then(Value::as_u64).unwrap_or(0)
}

/// The columns of one process's memory while calls wait.
fn waiting(s: &Map<String, Value>) -> String {
    ["RssAnon", "VmRSS", "Anonymous", "Rss", "Pss", "Threads"]
        .map(|name| field(s, name).to_string())
        .join(",")
}

fn children(parent: u32) -> Vec<Map<String, Value>> {
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| field(&status(*pid), "PPid") == u64::from(parent))
        .map(exact)
        .collect()
}

fn memory(fiber: &Path, work: &Path, out: &str, reps: usize, wait: &str) -> Res<()> {
    make_audio(work)?;
    let server = Server::start(wait)?;
    let half = Duration::from_millis(wait.parse::<u64>()? / 2);
    let mut out = fs::File::create(out)?;
    writeln!(
        out,
        "rep,body,at_once,way,process,rss_anon_before,rss_anon_after,vm_hwm,\
         rss_anon,vm_rss,exact_anon,exact_rss,exact_pss,threads"
    )?;
    println!("load average at start: {}", load());
    for rep in 0..reps {
        for (body, file) in [("audio", "audio.wav"), ("tiny", "tiny.wav")] {
            for n in LEVELS {
                // A fresh hub each time, after one call.
                let home = work.join(format!("home-{rep}-{body}-{n}"));
                let hub = HubClient::start(fiber, &home)?;
                let setup = Setup {
                    url: &server.url,
                    audio: work.join(file),
                    logs: work.join("logs"),
                    hub: Some(&hub),
                    probe: true,
                };
                setup.burst(Way::Hub, 1)?;
                thread::sleep(Duration::from_millis(200));
                let pid = hub.child.id();
                let before = status(pid);
                let (calls, during, processes) = thread::scope(|scope| {
                    let calls = scope.spawn(|| setup.burst(Way::Hub, n).map_err(|e| e.to_string()));
                    thread::sleep(half);
                    let seen = (exact(pid), children(pid));
                    let calls = calls.join().map_err(|_| "a burst panicked".to_owned())??;
                    Ok::<_, String>((calls, seen.0, seen.1))
                })?;
                thread::sleep(Duration::from_millis(200));
                let after = status(pid);
                if processes.len() != n {
                    return Err(format!("{} of {n} processes were waiting", processes.len()).into());
                }
                writeln!(
                    out,
                    "{rep},{body},{n},hub,hub,{},{},{},{}",
                    field(&before, "RssAnon"),
                    field(&after, "RssAnon"),
                    field(&after, "VmHWM"),
                    waiting(&during)
                )?;
                // Each peak is a process's own, read at its end; within a
                // burst it is not matched to the same process's other figures.
                for (s, (_, _, value)) in processes.iter().zip(&calls) {
                    let peak = value["peak_kib"].as_u64().ok_or("no peak")?;
                    writeln!(out, "{rep},{body},{n},hub,call,,,{peak},{}", waiting(s))?;
                }
                drop(hub);
                for way in ["direct", "library"] {
                    let mut child = Command::new(std::env::current_exe()?)
                        .args(["inproc", way, &n.to_string(), &server.url])
                        .arg(work.join(file))
                        .arg(work.join("logs").join(format!("{way}-{rep}-{body}-{n}")))
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()?;
                    let pid = child.id();
                    let mut stdin = child.stdin.take().ok_or("no stdin")?;
                    let mut said = BufReader::new(child.stdout.take().ok_or("no stdout")?);
                    let mut line = String::new();
                    said.read_line(&mut line)?;
                    let before = status(pid);
                    writeln!(stdin, "go")?;
                    thread::sleep(half);
                    let during = exact(pid);
                    line.clear();
                    said.read_line(&mut line)?;
                    if line.trim() != "done" {
                        return Err(format!("{way}: {line}").into());
                    }
                    let after = status(pid);
                    writeln!(
                        out,
                        "{rep},{body},{n},{way},program,{},{},{},{}",
                        field(&before, "RssAnon"),
                        field(&after, "RssAnon"),
                        field(&after, "VmHWM"),
                        waiting(&during)
                    )?;
                    drop(stdin);
                    child.wait()?;
                }
            }
        }
    }
    println!("load average at end: {}", load());
    Ok(())
}

/// One call, then `n` at once when told to, in a program of its own.
fn inproc(way: &str, n: usize, url: &str, audio: &str, logs: &str) -> Res<()> {
    let way = if way == "direct" {
        Way::Direct
    } else {
        Way::Library
    };
    fs::create_dir_all(logs)?;
    let setup = Setup {
        url,
        audio: audio.into(),
        logs: logs.into(),
        hub: None,
        probe: false,
    };
    let mut input = std::io::stdin().lines();
    setup.burst(way, 1)?;
    println!("ready");
    input.next();
    setup.burst(way, n)?;
    println!("done");
    // Stays until its memory is read.
    input.next();
    Ok(())
}

// ----------------------------------------------------------------- hub start

fn hub_start(fiber: &Path, work: &Path, out: &str, reps: usize) -> Res<()> {
    make_audio(work)?;
    let server = Server::start("0")?;
    let mut out = fs::File::create(out)?;
    writeln!(out, "rep,to_hello_us,first_call_us,second_call_us")?;
    println!("load average at start: {}", load());
    for rep in 0..reps {
        let hub = HubClient::start(fiber, &work.join(format!("start-{rep}")))?;
        let setup = Setup {
            url: &server.url,
            audio: work.join("tiny.wav"),
            logs: work.join("logs"),
            hub: Some(&hub),
            probe: false,
        };
        let first = &setup.burst(Way::Hub, 1)?[0];
        let second = &setup.burst(Way::Hub, 1)?[0];
        writeln!(
            out,
            "{rep},{},{},{}",
            hub.started_ns / 1_000,
            (first.1 - first.0) / 1_000,
            (second.1 - second.0) / 1_000
        )?;
    }
    println!("load average at end: {}", load());
    Ok(())
}
