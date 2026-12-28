use super::*;
use fakes::TempDir;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::Duration;

/// A host with 4 CPUs. Loads and nextest run statuses are taken in order;
/// the last of each repeats.
struct Fake {
    loads: Vec<f64>,
    runs: Vec<Option<i32>>,
    build: Option<i32>,
    load_reads: usize,
    test_runs: usize,
    commands: Vec<String>,
}

impl Fake {
    fn new(loads: &[f64], runs: &[Option<i32>]) -> Self {
        Self {
            loads: loads.to_vec(),
            runs: runs.to_vec(),
            build: Some(0),
            load_reads: 0,
            test_runs: 0,
            commands: Vec::new(),
        }
    }
}

fn nth<T: Copy>(values: &[T], n: usize) -> T {
    values[n.min(values.len() - 1)]
}

impl Host for Fake {
    fn stdout(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
        match program {
            "getconf" => Ok("4\n".to_owned()),
            "cargo" => Ok(r#"{"packages":[{"name":"main","version":"0.0.0"}]}"#.to_owned()),
            _ => {
                let load = nth(&self.loads, self.load_reads);
                self.load_reads += 1;
                assert_eq!((program, args), ("cat", &["/proc/loadavg"][..]));
                Ok(format!("{load} 1.00 1.00 2/300 4000\n"))
            }
        }
    }

    fn status(&mut self, program: &str, args: &[&str]) -> Result<Option<i32>, String> {
        self.commands.push(format!("{program} {}", args.join(" ")));
        if args.starts_with(&["nextest", "run"]) {
            self.test_runs += 1;
            return Ok(nth(&self.runs, self.test_runs - 1));
        }
        Ok(if program == "cargo" {
            self.build
        } else {
            Some(0)
        })
    }
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|&a| a.to_owned()).collect()
}

fn command_line(temp: &TempDir) -> Vec<String> {
    let summary = temp.path().join("summary.md");
    args(&[
        "--package",
        "main",
        "--binary",
        "fiber",
        "--module",
        "read_signals",
        "--runner",
        "ubuntu-24.04",
        "--summary",
        summary.to_str().unwrap(),
    ])
}

fn inputs(temp: &TempDir) -> Inputs {
    Inputs::parse(&command_line(temp)).unwrap()
}

/// Work that waits, so the tests put no load on the host.
fn idle() {
    thread::park_timeout(Duration::from_millis(10));
}

fn outcome(fake: &mut Fake) -> (bool, String) {
    let temp = TempDir::new("xtask-loaded-runs");
    let inputs = inputs(&temp);
    let passed = loaded_runs(&inputs, fake, "linux", idle).unwrap();
    (passed, std::fs::read_to_string(&inputs.summary).unwrap())
}

#[test]
fn thirty_loaded_passes_pass_and_the_table_names_the_runner_and_load() {
    let mut fake = Fake::new(&[4.0], &[Some(0)]);
    let (passed, summary) = outcome(&mut fake);
    assert!(passed);
    assert_eq!(fake.test_runs, 30);
    assert!(summary.starts_with("## Loaded runs on ubuntu-24.04\n"));
    assert!(summary.contains("Load made by 6 busy threads"));
    assert!(summary.contains("| 30 | 4 | 4.00 | passed |\n"));
    assert!(summary.contains("**Passed**: 30 counted runs."));
}

#[test]
fn the_command_answers_whether_the_runs_passed() {
    for (status, passed) in [(0, true), (100, false)] {
        let mut fake = Fake::new(&[4.0], &[Some(status)]);
        let temp = TempDir::new("xtask-loaded-runs");
        let answer = run(&command_line(&temp), &mut fake, "linux", idle);
        assert_eq!(answer, Ok(passed), "nextest exit {status}");
    }
}

#[test]
fn it_builds_before_it_runs_the_filter() {
    let mut fake = Fake::new(&[5.0], &[Some(0)]);
    outcome(&mut fake);
    assert_eq!(
        fake.commands[..4],
        [
            "cargo build -p fakes --example process-extension",
            "cargo build -p main@0.0.0 --examples",
            "cargo nextest list -p main@0.0.0 -E binary(=fiber) & test(/^read_signals::/)",
            "cargo nextest run -p main@0.0.0 -E binary(=fiber) & test(/^read_signals::/) --no-tests=fail",
        ]
    );
}

#[test]
fn a_failed_build_runs_nothing() {
    let mut fake = Fake::new(&[5.0], &[Some(0)]);
    fake.build = Some(101);
    let temp = TempDir::new("xtask-loaded-runs");
    let error = loaded_runs(&inputs(&temp), &mut fake, "linux", idle).unwrap_err();
    assert_eq!(
        error,
        "cargo build -p fakes --example process-extension failed"
    );
    assert_eq!(fake.test_runs, 0);
}

#[test]
fn the_first_run_waits_for_the_load() {
    let mut fake = Fake::new(&[1.0, 2.0, 4.0], &[Some(0)]);
    let (passed, _) = outcome(&mut fake);
    assert!(passed);
    assert_eq!(fake.commands[3..5], ["sleep 5", "sleep 5"]);
    assert_eq!(fake.test_runs, 30);
}

#[test]
fn a_run_below_the_cpu_count_does_not_count() {
    // The warm-up reads 4, then run 1 reads 3.99.
    let mut fake = Fake::new(&[4.0, 3.99, 4.0], &[Some(0)]);
    let (passed, summary) = outcome(&mut fake);
    assert!(passed);
    assert_eq!(fake.test_runs, 31);
    assert!(summary.contains("| 1 | 4 | 3.99 | passed, not counted: load below the CPU count |"));
}

#[test]
fn too_few_counted_runs_fail_at_the_limit() {
    let mut fake = Fake::new(&[1.0], &[Some(0)]);
    let (passed, summary) = outcome(&mut fake);
    assert!(!passed);
    assert_eq!(fake.test_runs, 60);
    assert!(summary.contains("**Failed**: only 0 of 30 runs counted in 60."));
}

#[test]
fn one_failed_run_fails_under_any_load() {
    for (status, result) in [
        (Some(100), "failed (exit 100)"),
        (Some(4), "failed: the filter selects no test on this runner"),
        (None, "failed (ended by a signal)"),
    ] {
        for load in [1.0, 9.0] {
            let mut fake = Fake::new(&[load], &[Some(0), status]);
            let (passed, summary) = outcome(&mut fake);
            assert!(!passed);
            assert_eq!(fake.test_runs, 2);
            assert!(summary.contains(&format!("| {result} |")), "{summary}");
            assert!(summary.contains("**Failed** at run 2."));
        }
    }
}

#[test]
fn the_load_is_read_as_each_platform_prints_it() {
    struct Prints(&'static str, Vec<String>);
    impl Host for Prints {
        fn stdout(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
            self.1.push(format!("{program} {}", args.join(" ")));
            Ok(self.0.to_owned())
        }
        fn status(&mut self, _: &str, _: &[&str]) -> Result<Option<i32>, String> {
            Err("unused".to_owned())
        }
    }
    let mut mac = Prints("{ 3.50 2.00 1.00 }\n", Vec::new());
    assert_eq!(load(&mut mac, "macos"), Ok(3.5));
    assert_eq!(mac.1, ["sysctl -n vm.loadavg"]);
    let mut linux = Prints("7.25 2.00 1.00 2/300 4000\n", Vec::new());
    assert_eq!(load(&mut linux, "linux"), Ok(7.25));
    assert_eq!(linux.1, ["cat /proc/loadavg"]);
    assert!(load(&mut Prints("", Vec::new()), "linux").is_err());
}

/// Real Cargo answers which packages there are and whether each `-p` names
/// one; nothing is built or run.
struct RealCargo(Fake);

impl Host for RealCargo {
    fn stdout(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
        if program == "cargo" {
            System.stdout(program, args)
        } else {
            self.0.stdout(program, args)
        }
    }

    fn status(&mut self, program: &str, args: &[&str]) -> Result<Option<i32>, String> {
        if let Some(at) = args.iter().position(|a| *a == "-p") {
            System.stdout("cargo", &["pkgid", "-p", args[at + 1]])?;
        }
        self.0.status(program, args)
    }
}

#[test]
fn a_package_that_shares_its_name_with_a_dependency_runs() {
    let temp = TempDir::new("xtask-loaded-runs");
    let mut list = command_line(&temp);
    list[1] = "log".to_owned();
    let mut host = RealCargo(Fake::new(&[4.0], &[Some(0)]));
    assert_eq!(run(&list, &mut host, "linux", idle), Ok(true));
    assert_eq!(host.0.test_runs, 30);
}

#[test]
fn hub_service_runs_its_ignored_test() {
    let temp = TempDir::new("xtask-loaded-runs");
    let mut list = command_line(&temp);
    list[3] = "hub_service".to_owned();
    list[5] = String::new();
    let mut fake = Fake::new(&[4.0], &[Some(0)]);
    assert_eq!(run(&list, &mut fake, "linux", idle), Ok(true));
    assert_eq!(
        fake.commands[2..4],
        [
            "cargo nextest list -p main@0.0.0 -E binary(=hub_service) --run-ignored all",
            "cargo nextest run -p main@0.0.0 -E binary(=hub_service) --no-tests=fail \
             --run-ignored all",
        ]
    );
}

#[test]
fn the_module_is_optional() {
    let inputs = Inputs::parse(&args(&[
        "--package",
        "main",
        "--binary",
        "screens",
        "--module",
        "",
        "--runner",
        "macos-26",
        "--summary",
        "s",
    ]))
    .unwrap();
    assert_eq!(inputs.filter, "binary(=screens)");
}

#[test]
fn an_input_that_is_not_a_name_is_refused() {
    for (flag, value) in [
        ("--package", ""),
        ("--package", "--workspace"),
        ("--binary", "a) | all("),
        ("--module", "a/ | all()"),
        ("--runner", "a b"),
    ] {
        let mut list = args(&[
            "--package",
            "main",
            "--binary",
            "fiber",
            "--module",
            "a::b",
            "--runner",
            "macos-26",
            "--summary",
            "s",
        ]);
        let at = list.iter().position(|a| a == flag).unwrap();
        list[at + 1] = value.to_owned();
        let error = Inputs::parse(&list).err().unwrap();
        assert!(error.starts_with(flag), "{flag} {value}: {error}");
    }
}

#[test]
fn dropping_the_busy_threads_stops_and_joins_them() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (sender, called) = mpsc::channel();
    let counter = Arc::clone(&calls);
    let busy = BusyThreads::start(2, move || {
        counter.fetch_add(1, Ordering::SeqCst);
        let _sent = sender.send(());
        idle();
    });
    fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&called)
        .unwrap();
    drop(busy);
    assert!(calls.load(Ordering::SeqCst) > 0);
    // Each thread held a clone of the counter until it ended.
    assert_eq!(Arc::strong_count(&calls), 1);
}

#[test]
fn the_system_host_reports_output_and_status() {
    assert_eq!(System.stdout("echo", &["hi"]), Ok("hi\n".to_owned()));
    assert!(System.stdout("false", &[]).is_err());
    assert_eq!(System.status("true", &[]), Ok(Some(0)));
    assert_eq!(System.status("false", &[]), Ok(Some(1)));
}
