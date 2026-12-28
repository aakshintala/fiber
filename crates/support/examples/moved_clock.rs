//! Runs the real System clock in an isolated process, for its environment seam.
#![allow(clippy::print_stdout, reason = "the jig's output is its interface")]
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use support::clock::{Clock, Parker, System, Wake, waiting};

fn main() -> ExitCode {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if !["park", "sleep", "off"].contains(&mode.as_str()) {
        return ExitCode::from(2);
    }
    let clock = System;
    let began = clock.now();
    let wall = clock.wall();
    println!(
        "ready {}",
        wall.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );
    let duration = if mode == "off" {
        Duration::ZERO
    } else {
        Duration::from_secs(3600)
    };
    let until = began + duration;
    let _waiting = waiting("jig.limit", until);
    if mode == "sleep" || mode == "off" {
        clock.sleep(duration);
    } else {
        let parker = Arc::new(Parker::new());
        let waker: Arc<dyn Wake> = parker.clone();
        clock.subscribe(Arc::downgrade(&waker));
        loop {
            let seen = parker.generation();
            if clock.now() >= until {
                break;
            }
            parker.park(&clock, Some(until), seen);
        }
    }
    println!(
        "done {} {}",
        clock.now().duration_since(began).as_millis(),
        clock
            .wall()
            .duration_since(wall)
            .unwrap_or_default()
            .as_millis()
    );
    ExitCode::SUCCESS
}
