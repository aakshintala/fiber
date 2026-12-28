//! An asker that reports some tools off, for the tests of what a line a
//! tool writes then leaves out.

use contract::ActionId;
use contract::tool::{Answered, Ask, Asking};

/// Reports `.0` off and is never asked.
pub(crate) struct Off(pub(crate) &'static [&'static str]);

impl Ask for Off {
    fn action(&self) -> ActionId {
        ActionId("a_1".to_owned())
    }

    fn answerable(&self) -> bool {
        false
    }

    #[allow(clippy::panic, reason = "test code: the call asks nothing")]
    fn ask(&self, _: Asking) -> Answered {
        panic!("the call asks nothing")
    }

    fn is_off(&self, name: &str) -> bool {
        self.0.contains(&name)
    }
}
