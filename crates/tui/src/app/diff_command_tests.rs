//! Tests for `/diff` (#3013): it opens the Changed files view the
//! panel's card opens.

use super::commands_testkit::{attached, connected, enter};
use crate::app::Effect;

#[test]
fn diff_opens_the_changed_files_view_and_clears_the_draft() {
    let mut app = attached();
    assert_eq!(enter(&mut app, "/diff"), Effect::None);
    assert_eq!(app.draft(), "");
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.title, "Changed files");
    // `docs/tui.md`, "Swapped views" > "Changed files": "Changed files  /diff".
    assert_eq!(frame.command, "/diff");
}

#[test]
fn diff_with_no_session_says_so_and_opens_nothing() {
    let mut app = connected();
    assert_eq!(enter(&mut app, "/diff"), Effect::None);
    assert!(app.session_view_screen(80).is_none());
    assert_eq!(app.notice(), Some("No session on screen."));
}
