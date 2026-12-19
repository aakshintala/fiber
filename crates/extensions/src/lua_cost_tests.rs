#![allow(clippy::unwrap_used, reason = "test code; a failure is the test's")]
#![allow(clippy::expect_used, reason = "test code; a failure is the test's")]
#![allow(clippy::panic, reason = "the test's wait deadline is its failure")]

use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use config::Secret;
use contract::GenerationId;
use contract::clock::Clock;
use contract::provider::{Provider, ToolChoiceSupport, ToolDefinition};
use fakes::Deadline;
use fakes::clock::FakeClock;
use serde_json::json;

use crate::test_support::{Inner, request};
use crate::{Error, LuaExtension, LuaProvider};

/// The hub's wait past a callback's own timeout before it gives up on the
/// callback's thread.
const GRACE: Duration = Duration::from_secs(1);

/// A test-local provider `p` whose package's `init.lua` is `script`, in a
/// fresh temporary directory, on `clock`.
fn provider_on(
    root: &fakes::TempDir,
    script: &str,
    clock: Arc<FakeClock>,
) -> (Arc<LuaProvider>, std::path::PathBuf) {
    let home = root.path().join("home");
    let dir = root.path().join("ext");
    ::support::private_fs::create_private_dir(&home).unwrap();
    fs::create_dir_all(dir.join("providers")).unwrap();
    fs::write(dir.join("providers/p.lua"), script).unwrap();
    let extension = Arc::new(LuaExtension::new("ext", dir.clone(), home, clock));
    (LuaProvider::new(extension, "p"), dir)
}

/// A provider `p` whose `cost.run` body is `body`, with a 1 s timeout.
fn cost_provider(root: &fakes::TempDir, body: &str) -> Arc<LuaProvider> {
    let script = format!(
        "fiber.provider(\"p\", {{ cost = {{ timeout = 1000, run = function(a) {body} end }} }})\n"
    );
    provider_on(root, &script, FakeClock::new()).0
}

#[track_caller]
fn cost(provider: &Arc<LuaProvider>, key: Option<&str>) -> Result<Option<f64>, Error> {
    let provider = Arc::clone(provider);
    let key = key.map(|k| Secret::new(k.to_owned()));
    fakes::within(
        "provider.cost",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            provider.cost(
                &GenerationId("gen-1".into()),
                "http://127.0.0.1:1/api/v1",
                key.as_ref(),
            )
        },
    )
}

#[test]
fn nothing_and_finite_numbers_at_or_above_zero_are_costs_and_the_rest_are_errors() {
    for (returned, want) in [
        ("nil", Some(None)),
        ("0", Some(Some(0.0))),
        ("0.0000072", Some(Some(0.0000072))),
        ("2", Some(Some(2.0))),
        ("-1", None),
        ("-0.000001", None),
        ("math.huge", None),
        ("0/0", None),
        ("\"0.1\"", None),
        ("{}", None),
    ] {
        let root = fakes::TempDir::new("fiber-lua-cost");
        let provider = cost_provider(&root, &format!("return {returned}"));
        let got = cost(&provider, None);
        match want {
            Some(want) => assert_eq!(got.unwrap(), want, "{returned}"),
            None => assert!(got.is_err(), "{returned}: {got:?}"),
        }
    }
}

#[test]
fn a_negative_number_is_a_bad_return_naming_the_callback() {
    let root = fakes::TempDir::new("fiber-lua-cost");
    let provider = cost_provider(&root, "return -1");
    let err = cost(&provider, None).unwrap_err();
    let Error::BadReturn { callback, .. } = &err else {
        panic!("{err:?}")
    };
    assert_eq!(callback, "p.cost");
}

#[test]
fn a_raised_error_is_an_error() {
    let root = fakes::TempDir::new("fiber-lua-cost");
    let provider = cost_provider(&root, "error(\"lookup broke\")");
    let err = cost(&provider, None).unwrap_err();
    assert!(matches!(err, Error::Lua { .. }), "{err:?}");
}

/// An empty file at `<dir>/go_<name>.lua`: a `require` of it runs the
/// registered observer, which signals once the callback reached the
/// `require`, and reads empty.
fn go_module(dir: &Path, name: &str) -> mpsc::Receiver<()> {
    let path = dir.join(format!("go_{name}.lua"));
    std::fs::File::create(&path).unwrap();
    let (tx, rx) = mpsc::channel();
    crate::lua::observe_load(
        path.canonicalize().unwrap(),
        Box::new(move || match tx.send(()) {
            Ok(()) | Err(mpsc::SendError(())) => {}
        }),
    );
    rx
}

#[test]
fn a_run_that_spins_past_its_timeout_is_a_timeout() {
    let root = fakes::TempDir::new("fiber-lua-cost");
    let clock = FakeClock::new();
    let (provider, dir) = provider_on(
        &root,
        "fiber.provider(\"p\", { cost = { timeout = 50, run = function()\n\
         require(\"go_spin\")\n\
         while true do end end } })\n",
        clock.clone(),
    );
    let went = go_module(&dir, "spin");
    let asked = clock.now();
    let (tx, result) = mpsc::channel();
    std::thread::spawn(move || {
        tx.send(provider.cost(&GenerationId("gen-1".into()), "http://h/v1", None))
    });
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for the callback to pass its clock check");
    assert!(
        clock.await_parked(
            asked + Duration::from_millis(50) + GRACE,
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ),
        "waited for the caller to park at the grace"
    );
    clock.advance_when_parked(
        Some(asked + Duration::from_millis(50) + GRACE),
        None,
        Duration::from_millis(50),
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    let err = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&result)
        .expect("waited for the spinning callback")
        .unwrap_err();
    let Error::Timeout {
        callback,
        timeout_ms,
        ..
    } = &err
    else {
        panic!("{err:?}")
    };
    assert_eq!((callback.as_str(), *timeout_ms), ("p.cost", 50));
}

#[test]
fn run_receives_the_generation_its_base_url_and_its_key() {
    let root = fakes::TempDir::new("fiber-lua-cost");
    let provider = cost_provider(
        &root,
        "if a.generation_id == \"gen-1\" and a.base_url == \"http://127.0.0.1:1/api/v1\" \
         and a.key == \"sk-1\" then return 0.25 end error(\"unexpected argument\")",
    );
    assert_eq!(cost(&provider, Some("sk-1")).unwrap(), Some(0.25));
}

#[test]
fn without_a_key_run_receives_no_key() {
    let root = fakes::TempDir::new("fiber-lua-cost");
    let provider = cost_provider(
        &root,
        "if a.generation_id == \"gen-1\" and a.key == nil then return 0.5 end \
         error(\"unexpected argument\")",
    );
    assert_eq!(cost(&provider, None).unwrap(), Some(0.5));
}

fn tool(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: String::new(),
        input_schema: json!({"type": "object"}),
        deferred: false,
        hosted: None,
    }
}

#[test]
fn costed_without_cost_is_the_inner_provider_itself() {
    let root = fakes::TempDir::new("fiber-lua-cost");
    let (lua, _) = provider_on(
        &root,
        "fiber.provider(\"p\", { sign = { timeout = 1000, run = function() return {} end } })\n",
        FakeClock::new(),
    );
    let inner: Arc<dyn Provider> = Arc::new(Inner::default());
    let wrapped = {
        let inner = Arc::clone(&inner);
        fakes::within(
            "lua.costed",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || lua.costed(inner, "http://h/v1", None),
        )
        .unwrap()
    };
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&wrapped),
        Arc::as_ptr(&inner)
    ));
    assert!(wrapped.cost_lookup().is_none());
}

#[test]
fn costed_with_cost_delegates_calls_and_tools_and_looks_up_through_cost() {
    let root = fakes::TempDir::new("fiber-lua-cost");
    let (lua, _) = provider_on(
        &root,
        "fiber.provider(\"p\", { cost = { timeout = 1000, run = function(a) \
         if a.generation_id == \"gen-ok\" and a.key == \"sk-1\" then return 0.125 end \
         error(\"no such generation\") end } })\n",
        FakeClock::new(),
    );
    let inner = Arc::new(Inner::default());
    let wrapped = {
        let inner = Arc::clone(&inner) as Arc<dyn Provider>;
        fakes::within(
            "lua.costed",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || lua.costed(inner, "http://h/v1", Some(Secret::new("sk-1".into()))),
        )
        .unwrap()
    };
    let tools = [tool("b"), tool("a")];
    assert_eq!(wrapped.wire_tools(&tools), inner.wire_tools(&tools));
    let _call = wrapped.call(&request());
    assert_eq!(inner.calls.load(Ordering::SeqCst), 1);

    let lookup = wrapped.cost_lookup().unwrap();
    let found = {
        let lookup = Arc::clone(&lookup);
        fakes::within(
            "lookup.cost",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || lookup.cost(&GenerationId("gen-ok".into())),
        )
    };
    assert_eq!(found, Some(0.125));
    // A raised error is nothing to the loop.
    let missing = fakes::within(
        "lookup.cost",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || lookup.cost(&GenerationId("gen-gone".into())),
    );
    assert_eq!(missing, None);
}

#[test]
fn costed_forwards_whether_the_inner_provider_warms() {
    for warms in [false, true] {
        let root = fakes::TempDir::new("fiber-lua-cost");
        let (lua, _) = provider_on(
            &root,
            "fiber.provider(\"p\", { cost = { timeout = 1000, run = function() return 0 end } })\n",
            FakeClock::new(),
        );
        let inner: Arc<dyn Provider> = Arc::new(Inner {
            warms,
            ..Inner::default()
        });
        let wrapped = fakes::within(
            "lua.costed",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || lua.costed(inner, "http://h/v1", None),
        )
        .unwrap();
        assert!(wrapped.cost_lookup().is_some());
        assert_eq!(wrapped.warms(&request()), warms);
    }
}

/// `Inner` that answers a fixed `defers`. `Inner` keeps the trait default, so
/// a wrapper that forwarded nothing would look the same as the inner provider.
struct Deferring(bool);

impl Provider for Deferring {
    fn call(
        &self,
        request: &contract::provider::ModelRequest,
    ) -> Box<dyn contract::provider::ModelCall> {
        Inner::default().call(request)
    }

    fn wire_tools(
        &self,
        tools: &[ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        Inner::default().wire_tools(tools)
    }

    fn defers(&self) -> bool {
        self.0
    }
}

#[test]
fn costed_forwards_whether_the_inner_provider_defers() {
    for defers in [false, true] {
        let root = fakes::TempDir::new("fiber-lua-cost");
        let (lua, _) = provider_on(
            &root,
            "fiber.provider(\"p\", { cost = { timeout = 1000, run = function() return 0 end } })\n",
            FakeClock::new(),
        );
        let inner: Arc<dyn Provider> = Arc::new(Deferring(defers));
        let wrapped = fakes::within(
            "lua.costed",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || lua.costed(inner, "http://h/v1", None),
        )
        .unwrap();
        assert!(wrapped.cost_lookup().is_some());
        assert_eq!(wrapped.defers(), defers);
    }
}

#[test]
fn costed_forwards_the_inner_provider_s_tool_choice_support() {
    for support in [ToolChoiceSupport::Forced, ToolChoiceSupport::AutoOrNone] {
        let root = fakes::TempDir::new("fiber-lua-cost");
        let (lua, _) = provider_on(
            &root,
            "fiber.provider(\"p\", { cost = { timeout = 1000, run = function() return 0 end } })\n",
            FakeClock::new(),
        );
        let inner: Arc<dyn Provider> = Arc::new(Inner {
            tool_choice: Some(support),
            ..Inner::default()
        });
        let wrapped = fakes::within(
            "lua.costed",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || lua.costed(inner, "http://h/v1", None),
        )
        .unwrap();
        assert_eq!(wrapped.tool_choice_support(None), support);
        assert_eq!(
            wrapped.tool_choice_support(Some(contract::ThinkingLevel::Max)),
            support
        );
    }
}
