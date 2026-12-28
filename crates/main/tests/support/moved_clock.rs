//! Drives only debug child processes; this test process keeps real deadlines.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use super::Deadline;

pub(crate) struct MovedClock {
    directory: PathBuf,
    offset: Mutex<u64>,
}

pub(crate) struct Mark {
    name: &'static str,
    count: usize,
}

#[derive(Debug)]
pub(crate) struct Record {
    pub(crate) pid: u32,
    pub(crate) name: String,
    pub(crate) offset: u64,
}

impl MovedClock {
    pub(crate) fn new(root: &Path) -> Self {
        let directory = root.join("moved-clock");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("offset"), "0").unwrap();
        Self {
            directory,
            offset: Mutex::new(0),
        }
    }

    pub(crate) fn env(&self) -> (&'static str, &str) {
        ("FIBER_TEST_CLOCK", self.directory.to_str().unwrap())
    }

    fn records_at(directory: &Path) -> Vec<Record> {
        fs::read_to_string(directory.join("limits"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse().ok()?;
                let name = fields.next()?.to_owned();
                let offset = fields.next()?.parse().ok()?;
                if fields.next().is_some() {
                    return None;
                }
                Some(Record { pid, name, offset })
            })
            .collect()
    }

    pub(crate) fn mark(&self, name: &'static str) -> Mark {
        Mark {
            name,
            count: Self::records_at(&self.directory)
                .iter()
                .filter(|record| record.name == name)
                .count(),
        }
    }

    #[track_caller]
    pub(crate) fn wait_parked(&self, mark: Mark, deadline: Deadline) -> Record {
        use ::support::clock::Clock;
        let path = self.directory.join("limits");
        let directory = self.directory.clone();
        let name = mark.name;
        let deadline = deadline.start_wait();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while !deadline.left().is_zero() {
                if let Some(record) = Self::records_at(&directory)
                    .into_iter()
                    .filter(|record| record.name == name)
                    .nth(mark.count)
                {
                    let _sent = sent.send(record);
                    return;
                }
                ::support::clock::System.sleep(Duration::from_millis(5));
            }
        });
        match deadline.recv(&received) {
            Ok(record) => record,
            Err(error) => panic!(
                "waiting for a new {name} clock record: {error}; limits:\n{}",
                fs::read_to_string(path).unwrap_or_default()
            ),
        }
    }

    pub(crate) fn advance(&self, records: &[&Record], duration: Duration) {
        assert!(!records.is_empty(), "a move needs a wait signal");
        let mut offset = self.offset.lock().unwrap();
        for record in records {
            assert_eq!(record.offset, *offset, "stale clock wait: {record:?}");
        }
        let nanos = u64::try_from(duration.as_nanos()).unwrap();
        let next = offset.checked_add(nanos).unwrap();
        support::atomic::write_atomic(
            &self.directory.join("offset"),
            next.to_string().as_bytes(),
            0o600,
        )
        .unwrap();
        *offset = next;
    }
}
