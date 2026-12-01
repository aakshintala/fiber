//! Checks process ancestors for a Fiber session before the test gate runs
//! (`docs/workflow.md`, "The gate").

use contract::session_process::is_session_process;
use std::io::{self, Write as _};
use support::peer::{KernelProcessRead, Pid, walk_ancestors};

fn main() -> io::Result<()> {
    let current = Pid(std::process::id());
    let walk = match walk_ancestors(
        current,
        &KernelProcessRead,
        is_session_process,
        contract::session_process::is_keeper_process,
    ) {
        Ok(walk) => walk,
        Err(error) => {
            writeln!(
                io::stderr().lock(),
                "could not complete process ancestry at pid {}",
                error.pid
            )?;
            std::process::exit(2);
        }
    };
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for pid in walk.matched_pids {
        writeln!(stdout, "{pid}")?;
    }
    stdout.flush()
}
