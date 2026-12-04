use super::test_support::fixture;
use super::*;

#[test]
fn a_model_reader_outliving_switching_starts_nothing() {
    let fixture = fixture(false, false, &[]);
    let before = std::fs::read_to_string(&fixture.counter).unwrap();
    let QuotaReaders { model, .. } = fixture.switching.quota_readers();
    drop(fixture.switching);
    // The loader thread runs, finds no session and ends it: no provider
    // ever starts, so the view stays loading and the counter never moves.
    let view = model();
    assert!(matches!(view, QuotaView::Loading));
    assert_eq!(std::fs::read_to_string(&fixture.counter).unwrap(), before);
}
