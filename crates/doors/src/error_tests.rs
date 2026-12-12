use super::Error;
use contract::ErrorCode;
use std::io;

#[test]
fn every_hub_failure_has_its_stable_code() {
    let io_error = || io::Error::other("test failure");
    for (error, code) in [
        (Error::UnknownHub { name: "box".into() }, ErrorCode::Usage),
        (
            Error::BadName {
                name: ".box".into(),
            },
            ErrorCode::Usage,
        ),
        (
            Error::BadAddress {
                why: "grammar".into(),
            },
            ErrorCode::Usage,
        ),
        (
            Error::StoredAddress {
                key: "hubs.box.address".into(),
                why: "grammar".into(),
            },
            ErrorCode::ConfigInvalid,
        ),
        (
            Error::MissingDefault { name: "box".into() },
            ErrorCode::ConfigInvalid,
        ),
        (
            Error::MissingToken { name: "box".into() },
            ErrorCode::CredentialMissing,
        ),
        (
            Error::Config(config::ConfigError::Override { arg: "bad".into() }),
            ErrorCode::Usage,
        ),
        (
            Error::Unreachable {
                hub: "box".into(),
                source: net::Error::Accept,
            },
            ErrorCode::ConnectionFailed,
        ),
        (
            Error::Unreachable {
                hub: "box".into(),
                source: net::Error::Tls {
                    reason: "certificate rejected".into(),
                },
            },
            ErrorCode::TlsFailed,
        ),
        (
            Error::Unreachable {
                hub: "box".into(),
                source: net::Error::Stalled {
                    idle: std::time::Duration::from_secs(1),
                },
            },
            ErrorCode::Timeout,
        ),
        (
            Error::Unreachable {
                hub: "box".into(),
                source: net::Error::ConnectTimedOut {
                    addr: std::net::SocketAddr::from(([127, 0, 0, 1], 443)),
                    limit: std::time::Duration::from_secs(1),
                },
            },
            ErrorCode::Timeout,
        ),
        (
            Error::Unreachable {
                hub: "box".into(),
                source: net::Error::ProxyRefused {
                    status_line: "HTTP/1.1 407 Proxy Authentication Required".into(),
                },
            },
            ErrorCode::HttpError,
        ),
        (
            Error::Unreachable {
                hub: "box".into(),
                source: net::Error::Upgrade {
                    status_line: "HTTP/1.1 403 Forbidden".into(),
                },
            },
            ErrorCode::HttpError,
        ),
        (
            Error::Unix {
                hub: "box".into(),
                path: "/tmp/socket".into(),
                source: io_error(),
            },
            ErrorCode::ConnectionFailed,
        ),
        (
            Error::Hello {
                hub: "box".into(),
                source: io_error(),
            },
            ErrorCode::ConnectionFailed,
        ),
        (
            Error::Refused {
                hub: "box".into(),
                message: "refused".into(),
            },
            ErrorCode::AuthenticationFailed,
        ),
        (Error::Local(io_error()), ErrorCode::IoFailed),
    ] {
        assert_eq!(error.code(), code, "{error}");
    }
}
