use super::*;

#[test]
fn two_pins_on_a_page_need_two_unpins() {
    let mut pins = Pins::default();
    pins.pin(3);
    pins.pin(3);
    pins.unpin(3);
    assert!(pins.contains(3), "one pin is still held");
    pins.unpin(3);
    assert!(!pins.contains(3), "the second unpin releases the page");
}
