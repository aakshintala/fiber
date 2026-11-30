//! A complete process reader for tests that must not inherit the runner's ancestry.

use support::peer::{EffectiveUid, KernelProcessRead, Pid, ProcessRead, ReadError};

/// Supplies an unrelated, complete chain ending at PID 1 for every peer.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessReadScript;

impl ProcessRead for ProcessReadScript {
    fn current_euid(&self) -> Result<EffectiveUid, ReadError> {
        KernelProcessRead.current_euid()
    }

    fn euid(&self, _pid: Pid) -> Result<EffectiveUid, ReadError> {
        self.current_euid()
    }

    fn parent(&self, pid: Pid) -> Result<Pid, ReadError> {
        Ok(if pid == Pid(1) { Pid(0) } else { Pid(1) })
    }

    fn argv(&self, pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
        if pid == Pid(1) {
            Ok(vec![b"/sbin/init".to_vec()])
        } else {
            Err(ReadError::Unreadable { pid, what: "argv" })
        }
    }
}
