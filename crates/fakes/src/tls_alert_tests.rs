use std::io::{Read, Write};
use std::net::TcpStream;

use super::{ALERT, TlsAlertOrigin};
use crate::MUST_SUCCEED_WITHIN;
use crate::deadline::Deadline;

#[test]
fn an_origin_answers_a_hello_with_a_fatal_alert_and_ends_when_the_client_closes() {
    let origin = TlsAlertOrigin::start().unwrap();
    assert_eq!(origin.url(), format!("https://{}/", origin.addr()));
    let mut client = TcpStream::connect(origin.addr()).unwrap();
    client.set_read_timeout(Some(MUST_SUCCEED_WITHIN)).unwrap();
    client.write_all(b"junk, standing for a hello").unwrap();
    let mut heard = [0_u8; 7];
    client.read_exact(&mut heard).unwrap();
    assert_eq!(heard, [0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x28]);
    assert_eq!(heard, ALERT);
    assert!(
        origin.await_alert(Deadline::after(MUST_SUCCEED_WITHIN)),
        "the origin signalled the alert"
    );
    drop(client);
    origin.finish(Deadline::after(MUST_SUCCEED_WITHIN));
}
