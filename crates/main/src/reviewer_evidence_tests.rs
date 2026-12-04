use std::path::PathBuf;
use std::sync::Arc;

use super::{Process, run};

#[test]
fn missing_json_flag_returns_failure() {
    let process = Process {
        clock: Arc::new(support::clock::System),
        exe: Ok(PathBuf::new()),
    };

    assert_eq!(run(false, &process), 1);
}
