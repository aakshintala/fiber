//! Model discovery never starts a login, whether or not a client is
//! attached (`docs/extensions.md`, `models()`).

use std::sync::Arc;

use contract::ErrorCode;
use contract::events::Event;
use serde_json::json;

use crate::test_support::{AttendedBrowser, Home, bounded};
use crate::{CredentialPair, ModelsArg};

/// Installs provider `p`, whose `credential()` catches a failed refresh and
/// then runs `login`. A refusal with `authentication_failed` fails the call;
/// anything else hands back a token, and `models()` would replace the list.
fn install(home: &Home, login: &str) {
    home.install("login", "");
    let package = home.home().join("extensions/fiber.test-login");
    let manifest = package.join("extension.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    value["providers"] = json!({"p":[]});
    std::fs::write(manifest, value.to_string()).unwrap();
    std::fs::create_dir(package.join("providers")).unwrap();
    std::fs::write(
        package.join("providers/p.lua"),
        format!(
            r#"fiber.provider("p", {{
  credential = {{ timeout = 5000, run = function()
    pcall(host.oauth.refresh, function() error("refresh") end)
    local ok, failure = pcall(function() {login} end)
    if not ok and failure.code == "authentication_failed" then error(failure) end
    return {{ token = "token", expires_at = 1800000000 }}
  end }},
  models = {{ timeout = 5000, run = function()
    return {{{{ id = "new-model", protocol = "openai-responses",
              base_url = "https://vendor.example/v1", context_window = 1000 }}}}
  end }},
}})"#
        ),
    )
    .unwrap();
}

struct Attended {
    session: Arc<super::SessionExtensions>,
    browser: Arc<AttendedBrowser>,
    events: Arc<fakes::emit::Recorder>,
}

impl Attended {
    fn load(home: &Home) -> Self {
        let session = home.load(&[]);
        let browser = Arc::new(AttendedBrowser::default());
        session.browse_with(browser.clone(), Arc::new(|| true));
        let events = Arc::new(fakes::emit::Recorder::default());
        session.emit_to(events.clone());
        Self {
            session,
            browser,
            events,
        }
    }

    fn login_notices(&self) -> usize {
        self.events
            .events()
            .iter()
            .filter(|event| matches!(event, Event::Notice(n) if n.code == ErrorCode::LoginUrl))
            .count()
    }
}

fn pair() -> CredentialPair {
    CredentialPair {
        credential: "p".into(),
        label: "default".into(),
    }
}

/// Refreshes the list with `login` in `credential()` and checks that nothing
/// reached the person and the cached list stayed.
fn discovery_refuses(login: &str) {
    let home = Home::new();
    install(&home, login);
    config::write_model_cache(&home.home(), "p", &json!([{"id": "cached-model"}])).unwrap();
    let cache = config::model_cache_file(&home.home(), "p").unwrap();
    let before = std::fs::read(&cache).unwrap();
    let attended = Attended::load(&home);
    let provider = attended.session.lua_providers()[0].1.clone();
    let failure = bounded(move || {
        provider
            .refresh_with_model_credentials(None, ModelsArg::default(), Some(pair()))
            .expect("a refresh starts")
            .join()
            .unwrap()
            .err()
    });
    assert_eq!(attended.browser.calls(), Vec::<String>::new());
    assert_eq!(attended.login_notices(), 0);
    assert_eq!(
        failure.map(|failure| failure.code()),
        Some(ErrorCode::ExtensionFailed)
    );
    assert_eq!(std::fs::read(&cache).unwrap(), before);
}

#[test]
fn discovery_credential_cannot_open_a_login() {
    discovery_refuses(r#"host.oauth.open("https://login.example")"#);
}

#[test]
fn discovery_credential_cannot_show_a_device_code() {
    discovery_refuses(r#"host.oauth.show("https://login.example", "CODE")"#);
}

#[test]
fn discovery_credential_cannot_listen_for_a_callback() {
    discovery_refuses("host.oauth.callback({ port = 8080 })");
}

#[test]
fn discovery_credential_cannot_poll_for_a_login() {
    let server = fakes::ProviderServer::start_responding(|_| {
        fakes::Response::status(200, r#"{"access_token":"x"}"#)
    })
    .unwrap();
    discovery_refuses(&format!(
        r#"host.oauth.poll({{ url = "{}/token" }})"#,
        server.url()
    ));
    assert_eq!(server.requests().len(), 0);
}

#[test]
fn the_request_path_still_logs_in_after_a_refused_discovery() {
    let home = Home::new();
    install(&home, r#"host.oauth.open("https://login.example")"#);
    let attended = Attended::load(&home);
    let provider = attended.session.lua_providers()[0].1.clone();
    bounded(move || {
        let refused = provider
            .refresh_with_model_credentials(None, ModelsArg::default(), Some(pair()))
            .expect("a refresh starts")
            .join()
            .unwrap();
        assert!(refused.is_err(), "{refused:?}");
        provider.token(&pair()).expect("the request logs in");
    });
    assert_eq!(attended.browser.calls(), ["open https://login.example"]);
    assert_eq!(attended.login_notices(), 1);
}
