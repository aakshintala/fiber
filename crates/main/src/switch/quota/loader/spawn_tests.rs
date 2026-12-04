use crate::switch::tests::{fixture, switching};

#[test]
fn a_failed_quota_loader_spawn_retries_but_a_successful_one_does_not() {
    let fixture = fixture("fiber-quota-spawn-retry");
    let switching = switching(&fixture, &[]);
    let store = switching.quota_store();
    let failed = store.answer_with_spawn(|_| Err(std::io::Error::other("spawn refused")));
    assert!(failed.0.is_empty());
    assert_eq!(failed.1, 80.0);
    assert!(!store.state.lock().unwrap().started);

    let mut starts = 0;
    store.answer_with_spawn(|store| {
        starts += 1;
        store.load();
        Ok(())
    });
    assert_eq!(starts, 1, "the next command retries the failed spawn");
    assert!(store.state.lock().unwrap().started);
    store.answer_with_spawn(|_| panic!("a successful loader is started only once"));
}
