//! A complete process reader for tests that must not inherit the runner's ancestry.

use support::peer::{EffectiveUid, Pid, ProcessRead, ReadError};

/// Supplies an unrelated, complete chain ending at PID 1 for every peer.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessReadScript;

impl ProcessRead for ProcessReadScript {
    fn current_euid(&self) -> Result<EffectiveUid, ReadError> {
        Ok(EffectiveUid(12_345))
    }

    fn euid(&self, _pid: Pid) -> Result<EffectiveUid, ReadError> {
        Ok(EffectiveUid(12_345))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provides_scripted_identity_and_complete_unrelated_ancestry() {
        let reader = ProcessReadScript;
        assert_eq!(reader.current_euid(), Ok(EffectiveUid(12_345)));
        assert_eq!(reader.euid(Pid(42)), Ok(EffectiveUid(12_345)));
        assert_eq!(reader.parent(Pid(42)), Ok(Pid(1)));
        assert_eq!(reader.parent(Pid(1)), Ok(Pid(0)));
        assert_eq!(reader.argv(Pid(1)), Ok(vec![b"/sbin/init".to_vec()]));
        assert_eq!(
            reader.argv(Pid(42)),
            Err(ReadError::Unreadable {
                pid: Pid(42),
                what: "argv"
            })
        );
    }
}
