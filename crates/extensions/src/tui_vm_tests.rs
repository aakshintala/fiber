#![allow(clippy::unwrap_used, reason = "test code; a failure is the test's")]
#![allow(clippy::expect_used, reason = "test code; a failure is the test's")]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use fakes::clock::FakeClock;
use serde_json::{Value, json};

use crate::tui_vm::{
    CommandRejection, FocusRejection, KeyBinding, KeyForm, KeyRejection, LayoutRect, OnKeyInput,
    RenderOut, SLOT_NAMES, SLOT_PREFIXES, Span, TuiCommand, TuiHandlerResult, TuiVm,
};
use crate::{Error, ErrorCode};

const MS: Duration = Duration::from_millis(1);

#[test]
fn loading_deadline_starts_before_source_read_and_precedes_read_error() {
    // Owner ruling 6397275683: read, compile and init share LOAD_TIMEOUT.
    for read_error in [false, true] {
        let clock = FakeClock::new();
        let result = TuiVm::load_with_source(
            "test",
            || {
                #[allow(
                    clippy::disallowed_methods,
                    reason = "no code under test waits on the clock (ruling 6179406086)"
                )]
                clock.advance(crate::lua::LOAD_TIMEOUT + MS);
                if read_error {
                    Err(Error::TuiLua("read failed".into()))
                } else {
                    Ok(
                        "fiber.slot('error_line', {timeout=100, render=function() return {} end})"
                            .into(),
                    )
                }
            },
            clock.clone(),
        );
        assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
    }
}

/// A VM loaded from `source` on a clock that moves only when a test says.
fn vm(source: &str) -> (Arc<FakeClock>, TuiVm) {
    let clock = FakeClock::new();
    let vm = TuiVm::load("test", source, clock.clone()).expect("the script loads");
    (clock, vm)
}

/// A VM with the one slot `notice`, timeout 100 ms, drawn by `render`.
fn notice(render: &str) -> (Arc<FakeClock>, TuiVm) {
    vm(&format!(
        "fiber.slot('error_line', {{ timeout = 100, render = function(input, width) {render} end }})"
    ))
}

fn none(_: &Value, _: u16) -> Vec<Vec<Span>> {
    Vec::new()
}

fn call(vm: &mut TuiVm, input: &Value) -> Result<Vec<Vec<Span>>, Error> {
    vm.call("error_line", Some("s1"), input, 80, &none)
}

/// Moves the clock by `by`, from inside a callback the VM is running:
/// the callback has started, and the clock moves only then. The suite's
/// one raw clock move; no code under test waits on the clock
/// (ruling 6179406086).
fn tick(clock: &FakeClock, by: Duration) {
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(by);
}

/// Calls `notice`, moving the clock by `by` from inside `builtin`: the
/// render has started, and the clock moves only then.
fn call_advancing(
    vm: &mut TuiVm,
    clock: &FakeClock,
    by: Duration,
) -> Result<Vec<Vec<Span>>, Error> {
    let advance = |_: &Value, _: u16| {
        tick(clock, by);
        Vec::new()
    };
    vm.call("error_line", Some("s1"), &json!({}), 80, &advance)
}

/// Runs the `raw` binding, moving the clock by `by` from inside `ticked`:
/// the handler has started, and the clock moves only then.
fn run_advancing(
    vm: &mut TuiVm,
    clock: Arc<FakeClock>,
    raw: &str,
    by: Duration,
) -> Result<bool, Error> {
    vm.lua()
        .globals()
        .set(
            "ticked",
            vm.lua()
                .create_function(move |_, ()| {
                    tick(&clock, by);
                    Ok(())
                })
                .unwrap(),
        )
        .unwrap();
    vm.run_key(raw, "s1").map(handled)
}

fn text(lines: &[Vec<Span>]) -> String {
    lines
        .iter()
        .flatten()
        .map(|span| span.text.as_str())
        .collect()
}

fn span(text: &str) -> Span {
    Span {
        text: text.to_owned(),
        ..Span::default()
    }
}

#[test]
fn a_renderer_returns_spans_with_every_field() {
    let (_, mut vm) = notice(
        "return { { { text = ' exit 0 ', fg = 'success', bg = 'surface', bold = true, \
         dim = true, italic = true, underline = true, link = 'https://x', click = 'badge' }, \
         { text = 'b' } }, {} }",
    );
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(
        lines,
        vec![
            vec![
                Span {
                    text: " exit 0 ".to_owned(),
                    fg: Some("success".to_owned()),
                    bg: Some("surface".to_owned()),
                    bold: true,
                    dim: true,
                    italic: true,
                    underline: true,
                    link: Some("https://x".to_owned()),
                    click: Some("badge".to_owned()),
                },
                span("b"),
            ],
            vec![],
        ]
    );
}

#[test]
fn a_false_flag_and_an_absent_one_both_read_as_false() {
    let (_, mut vm) = notice("return { { { text = 'a', bold = false }, { text = 'b' } } }");
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(lines, vec![vec![span("a"), span("b")]]);
}

#[test]
fn the_slots_are_listed_with_their_timeouts() {
    let (_, vm) = vm(
        "fiber.slot('error_line', { timeout = 100, render = function() end })\n\
                      fiber.slot('card:jobs', { timeout = 250, render = function() end })",
    );
    let slots = vm.slots();
    assert_eq!(slots.get("card:jobs"), Some(&(250 * MS)));
    assert_eq!(slots.get("error_line"), Some(&(100 * MS)));
}

#[test]
fn a_loop_past_the_timeout_is_cut_off_and_switches_the_vm_off() {
    let (clock, mut vm) = notice("builtin() while true do end");
    let result = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
    let later = call(&mut vm, &json!({}));
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
}

#[test]
fn a_pcall_cannot_swallow_the_timeout() {
    let (clock, mut vm) =
        notice("builtin() pcall(function() while true do end end) while true do end");
    let result = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
}

#[test]
fn a_wrapped_coroutine_is_cut_off() {
    let (clock, mut vm) = notice("builtin() coroutine.wrap(function() while true do end end)()");
    let result = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
}

#[test]
fn a_pcall_cannot_swallow_a_wrapped_timeout() {
    let (clock, mut vm) = notice(
        "builtin() pcall(coroutine.wrap(function() while true do end end)) while true do end",
    );
    let result = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
}

#[test]
fn a_created_coroutine_is_cut_off() {
    let (clock, mut vm) = notice(
        "builtin() local co = coroutine.create(function() while true do end end) \
         coroutine.resume(co) while true do end",
    );
    let result = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
}

#[test]
fn a_render_that_finishes_after_its_deadline_is_a_timeout() {
    let (clock, mut vm) = notice("builtin() return { { { text = 'late' } } }");
    let result = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
    let later = call(&mut vm, &json!({}));
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
}

#[test]
fn the_deadline_is_exactly_the_declared_timeout() {
    let (clock, mut vm) = notice("builtin() return { { { text = 'ok' } } }");
    let before = call_advancing(&mut vm, &clock, 99 * MS);
    assert_eq!(text(&before.unwrap()), "ok");
    // The clock stands 99 ms in; the next call's deadline is 100 ms from there.
    let at = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(at, Err(Error::TuiTimeout)), "{at:?}");
}

#[test]
fn one_millisecond_past_the_deadline_is_a_timeout() {
    let (clock, mut vm) = notice("builtin() return { { { text = 'ok' } } }");
    let result = call_advancing(&mut vm, &clock, 101 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
}

#[test]
fn a_render_that_yields_after_its_deadline_is_a_timeout() {
    let (clock, mut vm) = notice("builtin() coroutine.yield({})");
    let result = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
}

#[test]
fn a_render_that_yields_is_a_lua_error() {
    let (_, mut vm) = notice("coroutine.yield({ { { text = 'yielded' } } })");
    let result = call(&mut vm, &json!({}));
    let Err(Error::TuiLua(message)) = result else {
        panic!("expected a Lua error, got {result:?}");
    };
    assert!(message.contains("no host call"), "{message}");
    // A yield is an error, not a timeout: the VM stays on.
    let again = call(&mut vm, &json!({}));
    assert!(matches!(again, Err(Error::TuiLua(_))), "{again:?}");
}

#[test]
fn a_lua_error_carries_its_message_and_leaves_the_vm_on() {
    let (_, mut vm) =
        notice("if input.fail then error('x marks') end return { { { text = 'ok' } } }");
    let result = call(&mut vm, &json!({ "fail": true }));
    let Err(Error::TuiLua(message)) = result else {
        panic!("expected a Lua error, got {result:?}");
    };
    assert!(message.contains("x marks"), "{message}");
    assert_eq!(text(&call(&mut vm, &json!({})).unwrap()), "ok");
}

#[test]
fn a_return_table_with_a_looping_index_is_read_without_firing_it() {
    let (_, mut vm) = notice(
        "return setmetatable({}, { __index = function() while true do end end, \
         __len = function() while true do end end })",
    );
    let lines = call(&mut vm, &json!({})).unwrap();
    assert!(lines.is_empty());
}

#[test]
fn a_span_with_a_looping_index_is_read_without_firing_it() {
    let (_, mut vm) = notice(
        "local span = setmetatable({ text = 'a' }, { __index = function() while true do end end }) \
         return { { span } }",
    );
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(lines, vec![vec![span("a")]]);
}

#[test]
fn the_base_library_has_no_io_and_no_require() {
    let (_, mut vm) = notice(
        "local present = {} \
         for _, name in ipairs({ 'print', 'warn', 'dofile', 'loadfile', 'require', 'io', 'os', 'package' }) do \
           if rawget(_G, name) ~= nil then present[#present + 1] = name end \
         end \
         return { { { text = table.concat(present, ',') } } }",
    );
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(lines, vec![vec![span("")]]);
}

#[test]
fn require_is_a_lua_error() {
    let (_, mut vm) = notice("require('x')");
    assert!(matches!(call(&mut vm, &json!({})), Err(Error::TuiLua(_))));
}

#[test]
fn off_wins_over_no_slot_and_no_slot_over_shape() {
    let (clock, mut vm) = notice("builtin() while true do end");
    // An absent slot with a non-object input: no slot comes before shape.
    let missing = vm.call("home", Some("s1"), &json!([1]), 80, &none);
    assert!(matches!(missing, Err(Error::TuiNoSlot(name)) if name == "home"));
    // A registered slot with a non-object input: shape.
    let shape = vm.call("error_line", Some("s1"), &json!([1]), 80, &none);
    assert!(matches!(shape, Err(Error::TuiShape(_))), "{shape:?}");
    let timed_out = call_advancing(&mut vm, &clock, 100 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)));
    // Off now answers first, for an absent slot and a non-object input.
    let off = vm.call("home", Some("s1"), &json!([1]), 80, &none);
    assert!(matches!(off, Err(Error::TuiOff)), "{off:?}");
}

#[test]
fn a_huge_timeout_registers_and_is_never_cut_off() {
    let (clock, mut vm) = vm("fiber.slot('error_line', { timeout = math.maxinteger, \
         render = function() builtin() return { { { text = 'ok' } } } end })");
    let lines = call_advancing(&mut vm, &clock, Duration::from_secs(3600)).unwrap();
    assert_eq!(text(&lines), "ok");
}

#[test]
fn two_vms_do_not_share_globals() {
    let (_, mut first) = vm("seen = 'one' fiber.slot('error_line', { timeout = 100, \
                             render = function() return { { { text = seen } } } end })");
    let (_, mut second) = vm("fiber.slot('error_line', { timeout = 100, \
                              render = function() return { { { text = tostring(seen) } } } end })");
    assert_eq!(text(&call(&mut first, &json!({})).unwrap()), "one");
    assert_eq!(text(&call(&mut second, &json!({})).unwrap()), "nil");
}

fn refused(source: &str) -> String {
    let clock = FakeClock::new();
    match TuiVm::load("test", source, clock) {
        Err(Error::TuiRegistration(message)) => message,
        other => panic!("expected a registration refusal, got {other:?}"),
    }
}

#[test]
fn a_slot_without_a_timeout_is_refused_by_name() {
    let message = refused("fiber.slot('error_line', { render = function() end })");
    assert!(
        message.contains("error_line") && message.contains("timeout"),
        "{message}"
    );
}

#[test]
fn a_timeout_must_be_a_positive_whole_number() {
    for bad in ["0", "-1", "1.5", "'100'"] {
        let message = refused(&format!(
            "fiber.slot('error_line', {{ timeout = {bad}, render = function() end }})"
        ));
        assert!(message.contains("timeout"), "{bad}: {message}");
    }
    let (_, vm) = vm("fiber.slot('error_line', { timeout = 1, render = function() end })");
    assert_eq!(vm.slots().get("error_line"), Some(&MS));
}

#[test]
fn a_render_must_be_a_function() {
    let message = refused("fiber.slot('error_line', { timeout = 100, render = 'x' })");
    assert!(message.contains("render"), "{message}");
}

#[test]
fn an_unknown_slot_is_refused_by_name() {
    let message = refused("fiber.slot('banner', { timeout = 100, render = function() end })");
    assert!(message.contains("banner"), "{message}");
}

#[test]
fn the_notice_slot_is_refused_as_an_unknown_name() {
    let message = refused("fiber.slot('notice', { timeout = 100, render = function() end })");
    assert!(message.contains("notice"), "{message}");
}

#[test]
fn the_panel_slots_are_refused_as_unknown_names() {
    for slot in ["approval", "question_form", "repository_offer"] {
        let message = refused(&format!(
            "fiber.slot('{slot}', {{ timeout = 100, render = function() end }})"
        ));
        assert!(message.contains(slot), "{message}");
    }
}

#[test]
fn a_prefixed_slot_needs_a_suffix() {
    for prefix in SLOT_PREFIXES {
        let bare = refused(&format!(
            "fiber.slot('{prefix}', {{ timeout = 100, render = function() end }})"
        ));
        assert!(bare.contains(prefix), "{bare}");
        let (_, vm) = vm(&format!(
            "fiber.slot('{prefix}x', {{ timeout = 100, render = function() end }})"
        ));
        assert!(vm.slots().contains_key(&format!("{prefix}x")));
    }
}

#[test]
fn a_duplicate_slot_is_refused_by_name() {
    let message = refused(
        "fiber.slot('error_line', { timeout = 100, render = function() end })\n\
         fiber.slot('error_line', { timeout = 100, render = function() end })",
    );
    assert!(message.contains("error_line"), "{message}");
}

#[test]
fn fiber_slot_after_load_is_a_lua_error() {
    let (_, mut vm) = notice("fiber.slot('home', { timeout = 100, render = function() end })");
    let result = call(&mut vm, &json!({}));
    assert!(matches!(result, Err(Error::TuiLua(_))), "{result:?}");
    assert!(!vm.slots().contains_key("home"));
}

#[test]
fn a_refusal_a_pcall_swallowed_still_fails_the_load() {
    let message = refused(
        "pcall(fiber.slot, 'banner', { timeout = 100, render = function() end })\n\
         fiber.slot('error_line', { timeout = 100, render = function() end })",
    );
    assert!(message.contains("banner"), "{message}");
}

#[test]
fn animate_is_accepted() {
    let (_, vm) = vm(
        "fiber.slot('error_line', { timeout = 100, animate = { interval_ms = 80 }, \
                      render = function() end })",
    );
    assert!(vm.slots().contains_key("error_line"));
}

#[test]
fn a_script_error_is_a_lua_error_naming_the_cause() {
    let clock = FakeClock::new();
    let result = TuiVm::load("test", "error('broken script')", clock);
    let Err(Error::Lua { extension, message }) = result else {
        panic!("expected a Lua error, got {result:?}");
    };
    assert_eq!(extension, "test");
    assert!(message.contains("broken script"), "{message}");
}

#[test]
fn a_syntax_error_is_a_lua_error() {
    let clock = FakeClock::new();
    let result = TuiVm::load("test", "fiber.slot(", clock);
    assert!(matches!(result, Err(Error::Lua { .. })), "{result:?}");
}

#[test]
fn a_script_that_yields_is_a_lua_error() {
    let clock = FakeClock::new();
    let result = TuiVm::load("test", "coroutine.yield()", clock);
    assert!(matches!(result, Err(Error::Lua { .. })), "{result:?}");
}

#[test]
fn a_json_null_reads_as_nil() {
    let (_, mut vm) =
        notice("return { { { text = tostring(input.error) .. tostring(input.code) } } }");
    let lines = call(&mut vm, &json!({ "error": null, "code": 7 })).unwrap();
    assert_eq!(text(&lines), "nil7");
}

#[test]
fn a_non_object_input_is_a_shape_and_runs_no_render() {
    let (_, mut vm) = notice("error('ran')");
    for input in [json!([1]), json!("x"), json!(null), json!(3)] {
        let result = call(&mut vm, &input);
        let Err(Error::TuiShape(message)) = result else {
            panic!("expected a shape error for {input}, got {result:?}");
        };
        assert!(message.contains("object"), "{message}");
    }
}

#[test]
fn the_session_id_reaches_the_render_and_overrides_the_input() {
    let (_, mut vm) = notice("return { { { text = input.session_id .. ':' .. input.n } } }");
    let lines = vm
        .call(
            "error_line",
            Some("s1"),
            &json!({ "n": 2, "session_id": "mine" }),
            80,
            &none,
        )
        .unwrap();
    assert_eq!(text(&lines), "s1:2");
}

#[test]
fn the_render_receives_the_width() {
    let (_, mut vm) = notice("return { { { text = tostring(width) } } }");
    let lines = vm
        .call("error_line", Some("s1"), &json!({}), 37, &none)
        .unwrap();
    assert_eq!(text(&lines), "37");
}

#[test]
fn builtin_returns_the_supplied_lines() {
    let builtin = |_: &Value, _: u16| {
        vec![vec![
            Span {
                text: "built".to_owned(),
                fg: Some("muted".to_owned()),
                bold: true,
                ..Span::default()
            },
            span("in"),
        ]]
    };
    let (_, mut vm) = notice("return builtin(input, width)");
    let lines = vm
        .call("error_line", Some("s1"), &json!({}), 80, &builtin)
        .unwrap();
    assert_eq!(
        lines,
        vec![vec![
            Span {
                text: "built".to_owned(),
                fg: Some("muted".to_owned()),
                bold: true,
                ..Span::default()
            },
            span("in"),
        ]]
    );
}

#[test]
fn layout_builtin_returns_a_region_map() {
    let (_, mut vm) = vm(
        "fiber.slot('layout', { timeout = 100, render = function(input,width) return builtin(input,width) end })",
    );
    let builtin = |_: &Value, width| {
        vec![(
            "conversation".to_owned(),
            LayoutRect {
                x: 0,
                y: 0,
                width: i64::from(width),
                height: 8,
            },
        )]
    };
    let regions = vm
        .call_layout(Some("s1"), &json!({"height": 8}), 12, &builtin)
        .unwrap();
    assert_eq!(
        regions,
        vec![(
            "conversation".to_owned(),
            LayoutRect {
                x: 0,
                y: 0,
                width: 12,
                height: 8,
            },
        )]
    );
}

#[test]
fn layout_decode_requires_lua_integers_and_exact_rectangle_fields() {
    let (_, mut float) = vm(
        "fiber.slot('layout', { timeout = 100, render = function() return {conversation={x=1.0,y=0,width=2,height=3}} end })",
    );
    let error = float
        .call_layout(Some("s1"), &json!({}), 10, &|_, _| Vec::new())
        .unwrap_err();
    assert!(matches!(error, Error::TuiShape(ref message) if message.contains("Lua integer")));

    let (_, mut missing) = vm(
        "fiber.slot('layout', { timeout = 100, render = function() return {conversation={y=0,width=2,height=3}} end })",
    );
    assert!(matches!(
        missing.call_layout(Some("s1"), &json!({}), 10, &|_, _| Vec::new()),
        Err(Error::TuiShape(message)) if message.contains("`x`")
    ));

    let (_, mut extra) = vm(
        "fiber.slot('layout', { timeout = 100, render = function() return {conversation={x=0,y=0,width=2,height=3,other=1}} end })",
    );
    assert!(matches!(
        extra.call_layout(Some("s1"), &json!({}), 10, &|_, _| Vec::new()),
        Err(Error::TuiShape(message)) if message.contains("only `x`, `y`, `width` and `height`")
    ));

    let (_, mut non_string_key) = vm(
        "fiber.slot('layout', { timeout = 100, render = function() return {[1]={x=0,y=0,width=2,height=3}} end })",
    );
    assert!(matches!(
        non_string_key.call_layout(Some("s1"), &json!({}), 10, &|_, _| Vec::new()),
        Err(Error::TuiShape(message)) if message.contains("region names must be strings")
    ));
}

#[test]
fn builtin_gets_the_original_input_and_the_width_the_render_passes() {
    let seen = RefCell::new(Vec::new());
    let builtin = |input: &Value, width: u16| {
        seen.borrow_mut().push((input.clone(), width));
        Vec::new()
    };
    let (_, mut vm) = notice("return builtin({ changed = true }, width - 6)");
    let input = json!({ "name": "shell" });
    vm.call("error_line", Some("s1"), &input, 80, &builtin)
        .unwrap();
    // The table the render passed is ignored, and so is the injected
    // `session_id`; the width it passed is used.
    assert_eq!(*seen.borrow(), vec![(input.clone(), 74)]);
    let (_, mut plain) = notice("return builtin()");
    plain
        .call("error_line", Some("s1"), &input, 80, &builtin)
        .unwrap();
    assert_eq!(seen.borrow().last(), Some(&(input, 80)));
}

#[test]
fn builtin_expires_when_the_call_ends() {
    let (_, mut vm) = vm(
        "fiber.slot('error_line', { timeout = 100, render = function() kept = builtin return {} end })\n\
         fiber.slot('home', { timeout = 100, render = function() \
         return { { { text = tostring(pcall(kept)) } } } end })",
    );
    vm.call("error_line", Some("s1"), &json!({}), 80, &none)
        .unwrap();
    let lines = vm.call("home", Some("s1"), &json!({}), 80, &none).unwrap();
    assert_eq!(text(&lines), "false");
}

#[test]
fn an_unregistered_slot_has_no_slot() {
    let (_, mut vm) = notice("return {}");
    let result = vm.call("reply", Some("s1"), &json!({}), 80, &none);
    assert!(matches!(result, Err(Error::TuiNoSlot(name)) if name == "reply"));
}

#[test]
fn a_wrong_shape_is_named() {
    let cases = [
        ("return 'text'", "lines"),
        ("return nil", "lines"),
        ("return { 'line' }", "line"),
        ("return { { 'span' } }", "span"),
        ("return { { { bold = true } } }", "text"),
        ("return { { { text = 5 } } }", "text"),
        ("return { { { text = 'a', fg = 5 } } }", "fg"),
        ("return { { { text = 'a', bg = true } } }", "bg"),
        ("return { { { text = 'a', link = {} } } }", "link"),
        ("return { { { text = 'a', click = 1 } } }", "click"),
        ("return { { { text = 'a', bold = 'yes' } } }", "bold"),
        ("return { { { text = 'a', dim = 1 } } }", "dim"),
        ("return { { { text = 'a', italic = 'no' } } }", "italic"),
        ("return { { { text = 'a', underline = {} } } }", "underline"),
    ];
    for (body, field) in cases {
        let (_, mut vm) = notice(body);
        let result = call(&mut vm, &json!({}));
        let Err(Error::TuiShape(message)) = result else {
            panic!("`{body}`: expected a shape error, got {result:?}");
        };
        assert!(message.contains(field), "`{body}`: {message}");
        // A wrong shape leaves the VM on.
        let again = call(&mut vm, &json!({}));
        assert!(matches!(again, Err(Error::TuiShape(_))), "{again:?}");
    }
}

#[test]
fn a_span_with_no_text_is_a_shape() {
    let (_, mut vm) = notice("return { { { fg = 'success' } } }");
    assert!(matches!(call(&mut vm, &json!({})), Err(Error::TuiShape(_))));
}

#[test]
fn the_slot_table_in_the_doc_is_the_slot_set_in_the_code() {
    let doc = include_str!("../../../docs/tui.md");
    let table = doc
        .split("### The slots")
        .nth(1)
        .and_then(|rest| rest.split("\n###").next())
        .expect("docs/tui.md has a `The slots` section");
    let mut fixed = BTreeSet::new();
    let mut prefixed = BTreeSet::new();
    // Only the slot table: the per-slot field tables below it share the
    // row shape, so stop at the first line past the slot table.
    let mut past_slots = false;
    for line in table.lines() {
        if let Some(row) = line.strip_prefix("| `") {
            past_slots = true;
            let name = row.split('`').next().expect("a backticked slot name");
            match name.split_once('<') {
                Some((prefix, _)) => prefixed.insert(prefix.to_owned()),
                None => fixed.insert(name.to_owned()),
            };
        } else if past_slots {
            break;
        }
    }
    let own_fixed: BTreeSet<String> = SLOT_NAMES.iter().map(|name| (*name).to_owned()).collect();
    let own_prefixed: BTreeSet<String> = SLOT_PREFIXES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(fixed, own_fixed);
    assert_eq!(prefixed, own_prefixed);
}

#[test]
fn a_renderer_failure_is_hook_failed_and_the_rest_are_extension_failed() {
    let (clock, mut vm) = notice("builtin({}) return {}");
    let failed = [
        TuiVm::load("test", "error('x')", FakeClock::new()).unwrap_err(),
        TuiVm::load("test", "fiber.slot('banner', {})", FakeClock::new()).unwrap_err(),
        vm.call("home", Some("s1"), &json!({}), 80, &none)
            .unwrap_err(),
        call_advancing(&mut vm, &clock, 100 * MS).unwrap_err(),
        call(&mut vm, &json!({})).unwrap_err(),
    ];
    for error in failed {
        assert_eq!(error.code(), ErrorCode::ExtensionFailed, "{error:?}");
    }
    let (_, mut vm) = notice("if input.fail then error('x') end return {}");
    let errored = call(&mut vm, &json!({ "fail": true })).unwrap_err();
    let shaped = call(&mut vm, &json!(1)).unwrap_err();
    assert!(matches!(errored, Error::TuiLua(_)), "{errored:?}");
    assert!(matches!(shaped, Error::TuiShape(_)), "{shaped:?}");
    for error in [errored, shaped] {
        assert_eq!(error.code(), ErrorCode::HookFailed, "{error:?}");
    }
}

// Kills the MISSED CI mutant at tui_vm.rs:161:9 (Debug for TuiVm::fmt).
#[test]
fn debug_names_the_extension_and_its_slots() {
    let vm = TuiVm::load(
        "acme-badge",
        "fiber.slot('error_line', { timeout = 100, render = function() end })",
        FakeClock::new(),
    )
    .expect("the script loads");
    let shown = format!("{vm:?}");
    assert!(shown.contains("acme-badge"), "{shown}");
    assert!(shown.contains("error_line"), "{shown}");
}

/// A VM with the one animated slot `notice`, timeout 100 ms and the raw
/// interval 500 ms, drawn by `render`.
fn animated(render: &str) -> (Arc<FakeClock>, TuiVm) {
    vm(&format!(
        "fiber.slot('error_line', {{ timeout = 100, animate = {{ interval_ms = 500 }}, render = function(input, width) {render} end }})"
    ))
}

/// The frame wall time the animated helpers send: a fixed Unix
/// millisecond, so the tests pin the value Lua reads.
const NOW_MS: u64 = 1_720_000_000_000;

/// Calls `notice` as frame `frame` at [`NOW_MS`], the seam's animated path.
fn call_frame(vm: &mut TuiVm, input: &Value, frame: u64) -> Result<RenderOut, Error> {
    vm.call_animated("error_line", Some("s1"), input, 80, frame, NOW_MS, &none)
}

/// Calls `notice` as frame `frame` at [`NOW_MS`], moving the clock by
/// `by` from inside `builtin`: the render has started, and the clock
/// moves only then.
fn call_frame_advancing(
    vm: &mut TuiVm,
    clock: &FakeClock,
    by: Duration,
    frame: u64,
) -> Result<RenderOut, Error> {
    let advance = |_: &Value, _: u16| {
        #[allow(
            clippy::disallowed_methods,
            reason = "no code under test waits on the clock (ruling 6179406086)"
        )]
        clock.advance(by);
        Vec::new()
    };
    vm.call_animated(
        "error_line",
        Some("s1"),
        &json!({}),
        80,
        frame,
        NOW_MS,
        &advance,
    )
}

fn out_text(out: &RenderOut) -> String {
    text(&out.lines)
}

#[test]
fn animate_is_refused_unless_a_table_with_a_positive_whole_interval() {
    for bad in [
        "80",
        "{ interval_ms = 0 }",
        "{ interval_ms = -1 }",
        "{ interval_ms = 1.5 }",
        "{ interval_ms = '100' }",
        "{ }",
    ] {
        let message = refused(&format!(
            "fiber.slot('error_line', {{ timeout = 100, animate = {bad}, render = function() end }})"
        ));
        assert!(
            message.contains("error_line") && message.contains("interval_ms"),
            "{bad}: {message}"
        );
    }
    // At the edge one millisecond registers.
    let (_, vm) = vm(
        "fiber.slot('error_line', { timeout = 100, animate = { interval_ms = 1 }, \
         render = function() end })",
    );
    assert_eq!(vm.animate("error_line"), Some(MS));
}

#[test]
fn animate_with_a_key_beside_interval_ms_is_refused() {
    // `docs/extensions.md`, "Commands and screens": any other animate shape fails
    // registration, naming the slot.
    for bad in [
        "{ interval_ms = 500, extra = 1 }",
        "{ interval_ms = 500, [1] = 2 }",
    ] {
        let message = refused(&format!(
            "fiber.slot('error_line', {{ timeout = 100, animate = {bad}, render = function() end }})"
        ));
        assert!(
            message.contains("error_line") && message.contains("interval_ms"),
            "{bad}: {message}"
        );
    }
}

#[test]
fn an_interval_below_the_tick_floor_stores_the_raw_value() {
    // No error here: the adapter normalizes to the 120 ms floor at
    // registration, and the seam clamps its dues and asks.
    let (_, vm) = vm(
        "fiber.slot('error_line', { timeout = 100, animate = { interval_ms = 80 }, \
         render = function() end })",
    );
    assert_eq!(vm.animate("error_line"), Some(80 * MS));
}

#[test]
fn a_five_hundred_ms_interval_stores() {
    let (_, vm) = animated("return {}");
    assert_eq!(vm.animate("error_line"), Some(500 * MS));
}

#[test]
fn a_slot_without_animate_stores_none() {
    let (_, vm) = notice("return {}");
    assert_eq!(vm.animate("error_line"), None);
}

#[test]
fn the_frame_reaches_the_render_with_session_and_width() {
    let (_, mut vm) = animated(
        "return { { { text = input.frame .. ':' .. input.session_id .. ':' .. width } } }",
    );
    let out = call_frame(&mut vm, &json!({}), 3).unwrap();
    assert_eq!(out_text(&out), "3:s1:80");
    assert!(out.continues);
}

#[test]
fn a_plain_call_accepts_keyed_renderer_results() {
    let (_, mut vm) = notice("return { lines = { { { text = 'still' } } } }");
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(text(&lines), "still");

    let (_, mut vm) = notice("return { lines = { { { text = 'still' } } }, animate = false }");
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(text(&lines), "still");
}

#[test]
fn a_plain_call_sends_no_frame_key() {
    let (_, mut vm) = notice("return { { { text = tostring(input.frame) } } }");
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(text(&lines), "nil");
}

#[test]
fn an_animated_call_carries_frame_and_now() {
    let (_, mut vm) = animated("return { { { text = input.frame .. ':' .. input.now } } }");
    let out = vm
        .call_animated("error_line", Some("s1"), &json!({}), 80, 3, NOW_MS, &none)
        .unwrap();
    assert_eq!(out_text(&out), format!("3:{NOW_MS}"));
    assert!(out.continues);
}

#[test]
fn a_plain_call_sends_no_frame_and_no_now() {
    let (_, mut vm) =
        notice("return { { { text = tostring(input.frame) .. ':' .. tostring(input.now) } } }");
    let lines = call(&mut vm, &json!({})).unwrap();
    assert_eq!(text(&lines), "nil:nil");
}

#[test]
fn a_plain_animated_list_continues() {
    let (_, mut vm) = animated("return { { { text = 'tick' } } }");
    let out = call_frame(&mut vm, &json!({}), 0).unwrap();
    assert_eq!(out_text(&out), "tick");
    assert!(out.continues);
}

#[test]
fn a_lines_table_continues() {
    let (_, mut vm) = animated("return { lines = { { { text = 'tick' } } } }");
    let out = call_frame(&mut vm, &json!({}), 7).unwrap();
    assert_eq!(out_text(&out), "tick");
    assert!(out.continues);
}

#[test]
fn a_lines_table_with_animate_false_draws_then_stops() {
    let (_, mut vm) = animated("return { lines = { { { text = 'still' } } }, animate = false }");
    let out = call_frame(&mut vm, &json!({}), 7).unwrap();
    assert_eq!(out_text(&out), "still");
    assert!(!out.continues);
}

#[test]
fn an_animate_value_other_than_false_is_a_wrong_shape() {
    for animate in ["true", "0", "'no'", "{ }"] {
        let (_, mut vm) = animated(&format!(
            "return {{ lines = {{ {{ {{ text = 'tick' }} }} }}, animate = {animate} }}"
        ));
        let result = call_frame(&mut vm, &json!({}), 0);
        let Err(Error::TuiShape(message)) = result else {
            panic!("animate = {animate}: expected a shape error, got {result:?}");
        };
        assert!(message.contains("animate"), "{message}");
        // A wrong shape leaves the VM on.
        let again = call_frame(&mut vm, &json!({}), 0);
        assert!(matches!(again, Err(Error::TuiShape(_))), "{again:?}");
    }
}

#[test]
fn a_keyed_return_without_lines_is_a_wrong_shape() {
    let (_, mut vm) = animated("return { animate = false }");
    assert!(matches!(
        call_frame(&mut vm, &json!({}), 0),
        Err(Error::TuiShape(_))
    ));
}

#[test]
fn a_keyed_return_with_non_list_lines_is_a_wrong_shape() {
    let (_, mut vm) = animated("return { lines = 'tick' }");
    assert!(matches!(
        call_frame(&mut vm, &json!({}), 0),
        Err(Error::TuiShape(_))
    ));
}

#[test]
fn a_keyed_return_with_an_extra_key_is_a_wrong_shape() {
    for body in [
        "return { lines = { { { text = 'tick' } } }, extra = 1 }",
        "return { lines = { { { text = 'tick' } } }, animate = false, extra = 1 }",
    ] {
        let (_, mut vm) = animated(body);
        let result = call_frame(&mut vm, &json!({}), 0);
        assert!(
            matches!(result, Err(Error::TuiShape(_))),
            "{body}: {result:?}"
        );
    }
}

#[test]
fn empty_lines_are_valid_and_empty() {
    let (_, mut vm) = animated("return { lines = { } }");
    let out = call_frame(&mut vm, &json!({}), 0).unwrap();
    assert!(out.lines.is_empty());
    assert!(out.continues);
    let (_, mut vm) = animated("return { }");
    let out = call_frame(&mut vm, &json!({}), 0).unwrap();
    assert!(out.lines.is_empty());
    assert!(out.continues);
}

#[test]
fn a_non_table_animated_return_is_a_wrong_shape() {
    let (_, mut vm) = animated("return 'text'");
    assert!(matches!(
        call_frame(&mut vm, &json!({}), 0),
        Err(Error::TuiShape(_))
    ));
}

#[test]
fn an_animated_tick_past_its_deadline_switches_the_vm_off() {
    let (clock, mut vm) = animated("builtin() while true do end");
    let result = call_frame_advancing(&mut vm, &clock, 100 * MS, 0);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
    let later = call_frame(&mut vm, &json!({}), 1);
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
}

#[test]
fn a_sessionless_call_sends_no_session_id_key() {
    let (_, mut vm) = notice(
        "if input.session_id == nil then return {{{text='none'}}} else return {{{text=input.session_id}}} end",
    );
    let lines = vm.call("error_line", None, &json!({}), 80, &none).unwrap();
    assert_eq!(text(&lines), "none");
    let lines = vm
        .call("error_line", Some("s1"), &json!({}), 80, &none)
        .unwrap();
    assert_eq!(text(&lines), "s1");
}

/// The key rejections `source` records: the load succeeds, holding no
/// binding for the bad registration.
fn rejections(source: &str) -> (Vec<KeyBinding>, Vec<KeyRejection>) {
    let (_, vm) = vm(source);
    (vm.key_bindings(), vm.key_rejections())
}

fn handled(result: TuiHandlerResult) -> bool {
    match result {
        TuiHandlerResult::Handled(handled) => handled,
        other @ TuiHandlerResult::Open { .. } | other @ TuiHandlerResult::Close => {
            panic!("expected a legacy handled result, got {other:?}")
        }
    }
}

/// Runs the `raw` binding for session `s1`.
fn run(vm: &mut TuiVm, raw: &str) -> Result<bool, Error> {
    vm.run_key(raw, "s1").map(handled)
}

#[test]
fn fiber_key_registers_a_run_binding() {
    let (bindings, rejected) =
        rejections("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })");
    assert!(rejected.is_empty(), "{rejected:?}");
    assert_eq!(
        bindings,
        vec![KeyBinding {
            raw: "ctrl+o".to_owned(),
            form: KeyForm::Run { timeout: 100 * MS },
        }]
    );
}

#[test]
fn fiber_key_registers_action_bindings_with_and_without_a_variant() {
    let (bindings, rejected) = rejections(
        "fiber.key('alt+h', { action = 'move_word', variant = 'left' })\n\
         fiber.key('ctrl+n', { action = 'new_session' })",
    );
    assert!(rejected.is_empty(), "{rejected:?}");
    assert_eq!(
        bindings,
        vec![
            KeyBinding {
                raw: "alt+h".to_owned(),
                form: KeyForm::Action {
                    id: "move_word".to_owned(),
                    variant: Some("left".to_owned()),
                },
            },
            KeyBinding {
                raw: "ctrl+n".to_owned(),
                form: KeyForm::Action {
                    id: "new_session".to_owned(),
                    variant: None,
                },
            },
        ]
    );
}

#[test]
fn fiber_key_with_a_non_string_key_is_rejected() {
    for name in ["5", "nil"] {
        let (bindings, rejected) = rejections(&format!(
            "fiber.key({name}, {{ timeout = 100, run = function() end }})"
        ));
        assert!(bindings.is_empty(), "{name}: {bindings:?}");
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
        assert_eq!(rejected.len(), 1, "{name}: {rejected:?}");
        assert!(rejected[0].reason.contains("key"), "{name}: {rejected:?}");
    }
}

#[test]
fn fiber_key_with_a_non_table_spec_is_rejected() {
    for spec in ["5", "nil", "'run'"] {
        let (bindings, rejected) = rejections(&format!("fiber.key('ctrl+o', {spec})"));
        assert!(bindings.is_empty(), "{spec}: {bindings:?}");
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
        assert_eq!(rejected.len(), 1, "{spec}: {rejected:?}");
        assert!(
            rejected[0].reason.contains("ctrl+o"),
            "{spec}: {rejected:?}"
        );
    }
}

#[test]
fn fiber_key_with_neither_run_nor_action_is_rejected() {
    let (bindings, rejected) = rejections("fiber.key('ctrl+o', {})");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("run") && rejected[0].reason.contains("action"));
}

#[test]
fn fiber_key_with_both_run_and_action_is_rejected() {
    let (bindings, rejected) =
        rejections("fiber.key('ctrl+o', { timeout = 100, run = function() end, action = 'send' })");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("run") && rejected[0].reason.contains("action"));
}

#[test]
fn fiber_key_with_a_missing_or_invalid_timeout_names_timeout() {
    for timeout in ["nil", "0", "-1", "1.5", "'100'"] {
        let (bindings, rejected) = rejections(&format!(
            "fiber.key('ctrl+o', {{ timeout = {timeout}, run = function() end }})"
        ));
        assert!(bindings.is_empty(), "{timeout}: {bindings:?}");
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
        assert_eq!(rejected.len(), 1, "{timeout}: {rejected:?}");
        assert!(
            rejected[0].reason.contains("timeout"),
            "{timeout}: {rejected:?}"
        );
    }
    let (bindings, rejected) =
        rejections("fiber.key('ctrl+o', { run = function() return true end })");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("timeout"), "{rejected:?}");
}

#[test]
fn fiber_key_with_a_non_function_run_is_rejected() {
    let (bindings, rejected) = rejections("fiber.key('ctrl+o', { timeout = 100, run = 'yes' })");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("run"), "{rejected:?}");
}

#[test]
fn fiber_key_with_an_action_and_a_timeout_names_timeout() {
    let (bindings, rejected) =
        rejections("fiber.key('alt+h', { action = 'move_word', variant = 'left', timeout = 100 })");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("timeout"), "{rejected:?}");
}

#[test]
fn fiber_key_with_a_run_and_a_variant_names_variant() {
    let (bindings, rejected) = rejections(
        "fiber.key('ctrl+o', { timeout = 100, run = function() end, variant = 'left' })",
    );
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("variant"), "{rejected:?}");
}

#[test]
fn fiber_key_with_a_non_string_action_or_variant_is_rejected() {
    let (bindings, rejected) = rejections("fiber.key('ctrl+o', { action = 5 })");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("action"), "{rejected:?}");
    let (bindings, rejected) =
        rejections("fiber.key('alt+h', { action = 'move_word', variant = 5 })");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("variant"), "{rejected:?}");
}

#[test]
fn fiber_key_with_clear_then_quit_is_rejected() {
    let (bindings, rejected) = rejections("fiber.key('ctrl+q', { action = 'clear_then_quit' })");
    assert!(bindings.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1);
    assert!(
        rejected[0].reason.contains("clear_then_quit"),
        "{rejected:?}"
    );
}

#[test]
fn fiber_key_with_a_duplicate_raw_name_keeps_the_first() {
    let (bindings, rejected) = rejections(
        "fiber.key('ctrl+o', { timeout = 100, run = function() return true end })\n\
         fiber.key('ctrl+o', { timeout = 200, run = function() return false end })",
    );
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed shape; a second spelling is a duplicate and keeps the first.
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert!(rejected[0].reason.contains("ctrl+o"), "{rejected:?}");
    assert!(rejected[0].reason.contains("twice"), "{rejected:?}");
    assert_eq!(
        bindings,
        vec![KeyBinding {
            raw: "ctrl+o".to_owned(),
            form: KeyForm::Run { timeout: 100 * MS },
        }]
    );
}

#[test]
fn key_bindings_keep_registration_order_across_case() {
    let (bindings, rejected) = rejections(
        "fiber.key('ctrl+o', { action = 'toggle_ledgers' })\n\
         fiber.key('Ctrl+O', { action = 'send' })",
    );
    assert!(rejected.is_empty(), "{rejected:?}");
    // `docs/tui.md`, "When two extensions want one slot": the first registration to canonicalize to a key wins; ctrl+o and Ctrl+O canonicalize apart (uppercase reads as Shift), so both keep registration order.
    assert_eq!(
        bindings
            .iter()
            .map(|binding| binding.raw.as_str())
            .collect::<Vec<_>>(),
        vec!["ctrl+o", "Ctrl+O"]
    );
}

#[test]
fn fiber_slot_with_a_key_field_refuses_the_load() {
    let message = refused(
        "fiber.slot('error_line', { timeout = 100, key = 'ctrl+o', render = function() end })",
    );
    assert!(message.contains("key"), "{message}");
}

#[test]
fn fiber_key_after_load_is_a_lua_error_and_registers_nothing() {
    let (_, mut vm) =
        notice("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })");
    let result = call(&mut vm, &json!({}));
    assert!(matches!(result, Err(Error::TuiLua(_))), "{result:?}");
    assert!(vm.key_bindings().is_empty());
    assert!(vm.key_rejections().is_empty());
}

#[test]
fn run_key_returns_true_only_for_true() {
    for (body, handled) in [
        ("return true", true),
        ("return false", false),
        ("return nil", false),
        ("return", false),
    ] {
        let (_, mut vm) = vm(&format!(
            "fiber.key('ctrl+o', {{ timeout = 100, run = function() {body} end }})"
        ));
        assert_eq!(run(&mut vm, "ctrl+o").unwrap(), handled, "{body}");
    }
}

#[test]
fn run_key_on_an_action_only_or_unknown_key_is_not_handled() {
    let (_, mut vm) = vm(
        "fiber.key('alt+h', { action = 'move_word', variant = 'left' })\n\
         fiber.key('ctrl+o', { timeout = 100, run = function() return true end })",
    );
    assert!(!run(&mut vm, "alt+h").unwrap());
    assert!(!run(&mut vm, "ctrl+z").unwrap());
    // Neither call notifies or switches the VM off.
    assert!(vm.key_rejections().is_empty());
    assert!(run(&mut vm, "ctrl+o").unwrap());
}

#[test]
fn run_key_with_a_wrong_shape_is_a_shape() {
    for body in ["return 5", "return 'handled'", "return {}"] {
        let (_, mut vm) = vm(&format!(
            "fiber.key('ctrl+o', {{ timeout = 100, run = function() {body} end }})"
        ));
        assert!(
            matches!(run(&mut vm, "ctrl+o"), Err(Error::TuiShape(_))),
            "{body}"
        );
        // A wrong shape leaves the VM on.
        assert!(matches!(run(&mut vm, "ctrl+o"), Err(Error::TuiShape(_))));
    }
}

#[test]
fn run_key_with_a_lua_error_or_yield_is_a_lua_error() {
    let (_, mut vm) = vm(
        "fiber.key('ctrl+o', { timeout = 100, run = function() error('boom') end })\n\
         fiber.key('ctrl+p', { timeout = 100, run = function() coroutine.yield() end })",
    );
    let Err(Error::TuiLua(message)) = run(&mut vm, "ctrl+o") else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("boom"), "{message}");
    let Err(Error::TuiLua(message)) = run(&mut vm, "ctrl+p") else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("host call"), "{message}");
    // An error leaves the VM on.
    assert!(matches!(run(&mut vm, "ctrl+o"), Err(Error::TuiLua(_))));
}

#[test]
fn run_key_receives_only_the_session_id() {
    let (_, mut vm) = vm("fiber.key('ctrl+o', { timeout = 100, \
         run = function(input) return input.session_id == 's1' and input.key == nil end })");
    assert!(run(&mut vm, "ctrl+o").unwrap());
}

#[test]
fn a_run_that_finishes_before_its_deadline_is_handled() {
    let (clock, mut vm) =
        vm("fiber.key('ctrl+o', { timeout = 100, run = function() ticked() return true end })");
    assert!(run_advancing(&mut vm, clock, "ctrl+o", 99 * MS).unwrap());
}

#[test]
fn a_run_at_or_past_its_deadline_is_a_timeout() {
    let (clock, mut timed) =
        vm("fiber.key('ctrl+o', { timeout = 100, run = function() ticked() return true end })");
    let timed_out = run_advancing(&mut timed, clock.clone(), "ctrl+o", 100 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
    let later = run(&mut timed, "ctrl+o");
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
    let (fresh_clock, mut fresh) =
        vm("fiber.key('ctrl+o', { timeout = 100, run = function() ticked() return true end })");
    let past = run_advancing(&mut fresh, fresh_clock, "ctrl+o", 101 * MS);
    assert!(matches!(past, Err(Error::TuiTimeout)), "{past:?}");
}

#[test]
fn a_fresh_load_works_after_a_timeout() {
    let source =
        "fiber.key('ctrl+o', { timeout = 100, run = function() ticked() return true end })";
    let (clock, mut timed) = vm(source);
    let timed_out = run_advancing(&mut timed, clock, "ctrl+o", 100 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
    let (_, mut again) = vm(source);
    assert!(run_advancing(&mut again, FakeClock::new(), "ctrl+o", Duration::ZERO).unwrap());
}

/// A VM with the one slot `notice`, timeout 100 ms, whose click handler
/// is `body`.
fn clicking(body: &str) -> (Arc<FakeClock>, TuiVm) {
    vm(&format!(
        "fiber.slot('error_line', {{ timeout = 100, render = function() return {{}} end, \
         on_click = {{ timeout = 100, run = function(input) {body} end }} }})"
    ))
}

/// Runs the `notice` click handler for session `s1`.
fn click(vm: &mut TuiVm, id: &str) -> Result<bool, Error> {
    vm.run_click("error_line", id, Some("s1")).map(handled)
}

/// Runs the `notice` click handler, moving the clock by `by` from inside
/// `ticked`: the handler has started, and the clock moves only then.
fn click_advancing(vm: &mut TuiVm, clock: Arc<FakeClock>, by: Duration) -> Result<bool, Error> {
    vm.lua()
        .globals()
        .set(
            "ticked",
            vm.lua()
                .create_function(move |_, ()| {
                    tick(&clock, by);
                    Ok(())
                })
                .unwrap(),
        )
        .unwrap();
    vm.run_click("error_line", "badge", Some("s1")).map(handled)
}

#[test]
fn click_registration_matrix() {
    // A click handler registers on any slot, with no key binding involved:
    // clicks are not focus-gated.
    for slot in ["error_line", "home", "input_box", "ledger_row:shell"] {
        let (_, mut vm) = vm(&format!(
            "fiber.slot('{slot}', {{ timeout = 100, render = function() return {{}} end, \
             on_click = {{ timeout = 50, run = function() return true end }} }})"
        ));
        assert!(
            handled(vm.run_click(slot, "badge", Some("s1")).unwrap()),
            "{slot}"
        );
    }
    // Every bad `on_click` shape refuses the load, naming the slot.
    for (on_click, field) in [
        ("'x'", "on_click"),
        ("100", "on_click"),
        ("{ timeout = 100 }", "run"),
        ("{ run = function() end }", "timeout"),
        ("{ timeout = 0, run = function() end }", "timeout"),
        ("{ timeout = -1, run = function() end }", "timeout"),
        ("{ timeout = 1.5, run = function() end }", "timeout"),
        ("{ timeout = '100', run = function() end }", "timeout"),
        ("{ timeout = 100, run = 'x' }", "run"),
        ("{ timeout = 100, run = nil }", "run"),
    ] {
        let message = refused(&format!(
            "fiber.slot('error_line', {{ timeout = 100, render = function() end, on_click = {on_click} }})"
        ));
        assert!(
            message.contains("error_line") && message.contains(field),
            "{on_click}: {message}"
        );
    }
}

#[test]
fn builtin_view_slots_are_refused_and_owned_surfaces_load() {
    for slot in [
        "view:settings",
        "view:theme",
        "view:tools",
        "view:skills",
        "view:rules",
        "view:mcp",
        "view:credential",
        "view:doctor",
        "view:keys",
        "view:usage",
        "view:quota",
        "view:context",
        "view:status",
        "view:diff",
        "view:release_notes",
        "view:running_delegates",
        "view:jobs",
        "view:delegates",
        "view:call",
        "view:rewind",
        "view:hooks",
        "view:model",
        "view:model_picker",
        "view:login",
        "view:logout",
    ] {
        let message = refused(&format!(
            "fiber.slot('{slot}', {{ timeout = 100, render = function() return {{}} end }})"
        ));
        assert!(
            message.contains(&format!("`{slot}` is not a slot name")),
            "{message}"
        );
    }
    for slot in ["view:inspector", "overlay:settings"] {
        let (_, vm) = vm(&format!(
            "fiber.slot('{slot}', {{ timeout = 100, render = function() return {{}} end }})"
        ));
        assert!(vm.slots().contains_key(slot));
    }
}

#[test]
fn the_model_view_slot_is_refused() {
    let message =
        refused("fiber.slot('view:model', { timeout = 100, render = function() return {} end })");
    assert!(
        message.contains("`view:model` is not a slot name"),
        "{message}"
    );
}

#[test]
fn click_returns_and_wire() {
    for (body, handled) in [
        ("return true", true),
        ("return false", false),
        ("return nil", false),
        ("return", false),
    ] {
        let (_, mut vm) = clicking(body);
        assert_eq!(click(&mut vm, "badge").unwrap(), handled, "{body}");
    }
    // The handler receives exactly the session and the click id.
    let (_, mut vm) = clicking("return input.session_id == 's1' and input.click == 'badge'");
    assert!(click(&mut vm, "badge").unwrap());
    for body in ["return 5", "return 'handled'", "return {}"] {
        let (_, mut vm) = clicking(body);
        assert!(
            matches!(click(&mut vm, "badge"), Err(Error::TuiShape(_))),
            "{body}"
        );
        // A wrong shape leaves the VM on.
        assert!(matches!(click(&mut vm, "badge"), Err(Error::TuiShape(_))));
    }
    let (_, mut vm) = clicking("error('boom')");
    let Err(Error::TuiLua(message)) = click(&mut vm, "badge") else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("boom"), "{message}");
    // An error leaves the VM on.
    assert!(matches!(click(&mut vm, "badge"), Err(Error::TuiLua(_))));
}

#[test]
fn click_deadline_boundary() {
    let source = "fiber.slot('error_line', { timeout = 100, render = function() return {} end, \
         on_click = { timeout = 100, run = function() ticked() return true end } })";
    let (clock, mut early) = vm(source);
    assert!(click_advancing(&mut early, clock, 99 * MS).unwrap());
    let (clock, mut timed) = vm(source);
    let timed_out = click_advancing(&mut timed, clock, 100 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
    let later = click(&mut timed, "badge");
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
    let (clock, mut past) = vm(source);
    let timed_out = click_advancing(&mut past, clock, 101 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
}

#[test]
fn click_unknown_slot() {
    let (_, mut vm) = clicking("return true");
    // An unknown slot, and a slot with no click handler, answer
    // not-handled with no notice and no switch-off.
    assert!(!handled(vm.run_click("home", "badge", Some("s1")).unwrap()));
    let (_, mut bare) = notice("return {}");
    assert!(!handled(
        bare.run_click("error_line", "badge", Some("s1")).unwrap()
    ));
    assert!(click(&mut vm, "badge").unwrap());
}

#[test]
fn click_none_omits_field() {
    let (_, mut vm) = clicking("return input.session_id == nil and input.click == 'badge'");
    assert!(handled(vm.run_click("error_line", "badge", None).unwrap()));
}

#[test]
fn click_host_call_rejected() {
    let (_, mut vm) = vm(
        "fiber.slot('error_line', { timeout = 100, render = function() return {} end, \
         on_click = { timeout = 100, run = function() coroutine.yield() end } })\n\
         fiber.slot('home', { timeout = 100, render = function() return {} end, \
         on_click = { timeout = 100, run = function() return true end } })",
    );
    let Err(Error::TuiLua(message)) = vm.run_click("error_line", "badge", Some("s1")) else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("host call"), "{message}");
    // A rejected host call is an error, not a switch-off: the VM stays on.
    assert!(handled(vm.run_click("home", "badge", Some("s1")).unwrap()));
}

/// A VM with an input-box `on_key` callback whose body is `body`.
fn handling_key(body: &str) -> (Arc<FakeClock>, TuiVm) {
    vm(&format!(
        "fiber.slot('input_box', {{ timeout = 100, render = function() return {{}} end, \
         on_key = {{ timeout = 50, run = function(input) {body} end }} }})"
    ))
}

/// Calls the input-box key callback for session `s1`.
fn run_on_key(vm: &mut TuiVm, input: OnKeyInput<'_>) -> Result<bool, Error> {
    vm.run_on_key("input_box", input, Some("s1")).map(handled)
}

/// Calls the input-box key callback, advancing the clock only after it starts.
fn run_on_key_advancing(
    vm: &mut TuiVm,
    clock: Arc<FakeClock>,
    input: OnKeyInput<'_>,
    by: Duration,
) -> Result<bool, Error> {
    vm.lua()
        .globals()
        .set(
            "ticked",
            vm.lua()
                .create_function(move |_, ()| {
                    tick(&clock, by);
                    Ok(())
                })
                .unwrap(),
        )
        .unwrap();
    run_on_key(vm, input)
}

#[test]
fn on_key_registration_is_optional_and_validates_its_callback() {
    // `docs/extensions.md`, "Commands and screens": `on_key` is optional and has its own `{ timeout, run }` shape.
    for (on_key, field) in [
        ("'x'", "on_key"),
        ("100", "on_key"),
        ("{}", "timeout"),
        ("{ run = function() end }", "timeout"),
        ("{ timeout = 0, run = function() end }", "timeout"),
        ("{ timeout = -1, run = function() end }", "timeout"),
        ("{ timeout = 1.5, run = function() end }", "timeout"),
        ("{ timeout = '50', run = function() end }", "timeout"),
        ("{ timeout = 50 }", "run"),
        ("{ timeout = 50, run = 'x' }", "run"),
    ] {
        let message = refused(&format!(
            "fiber.slot('input_box', {{ timeout = 100, render = function() end, on_key = {on_key} }})"
        ));
        assert!(
            message.contains("input_box") && message.contains(field),
            "{on_key}: {message}"
        );
    }
    let (_, mut bare) = notice("return {}");
    assert!(!handled(
        bare.run_on_key("error_line", OnKeyInput::Key("ctrl+o"), Some("s1"))
            .unwrap()
    ));
    assert!(!handled(
        bare.run_on_key("missing", OnKeyInput::Text("a"), Some("s1"))
            .unwrap()
    ));
}

#[test]
fn on_key_receives_one_input_variant_and_the_session_id() {
    // `docs/extensions.md`, "Commands and screens": the callback receives `session_id` and exactly one key, text or paste field.
    for (input, field, value) in [
        (OnKeyInput::Key("ctrl+o"), "key", "ctrl+o"),
        (OnKeyInput::Text("typed text"), "text", "typed text"),
        (
            OnKeyInput::Paste("first line\n  second line"),
            "paste",
            "first line\\n  second line",
        ),
    ] {
        let body = format!(
            "local count = 0; for name, _ in pairs(input) do \
             count = count + 1; if name ~= 'session_id' and name ~= '{field}' then return false end end; \
             return count == 2 and input.session_id == 's1' and input.{field} == '{value}'"
        );
        let (_, mut vm) = handling_key(&body);
        assert!(run_on_key(&mut vm, input).unwrap(), "{field}");
    }
    let (_, mut home) = handling_key(
        "return input.session_id == nil and input.key == 'esc' and input.text == nil and input.paste == nil",
    );
    assert!(handled(
        home.run_on_key("input_box", OnKeyInput::Key("esc"), None)
            .unwrap()
    ));
}

#[test]
fn on_key_returns_true_only_for_true_and_preserves_callback_errors() {
    // `docs/tui.md`, "When an extension fails": false, nil, errors and wrong shapes do not handle the key.
    for (body, handled) in [
        ("return true", true),
        ("return false", false),
        ("return nil", false),
        ("return", false),
    ] {
        let (_, mut vm) = handling_key(body);
        assert_eq!(
            run_on_key(&mut vm, OnKeyInput::Key("esc")).unwrap(),
            handled,
            "{body}"
        );
    }
    for body in ["return 5", "return 'handled'", "return {}"] {
        let (_, mut vm) = handling_key(body);
        assert!(
            matches!(
                run_on_key(&mut vm, OnKeyInput::Key("esc")),
                Err(Error::TuiShape(_))
            ),
            "{body}"
        );
    }
    let (_, mut vm) = handling_key("error('boom')");
    let Err(Error::TuiLua(message)) = run_on_key(&mut vm, OnKeyInput::Key("esc")) else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("boom"), "{message}");
}

#[test]
fn on_key_host_calls_are_rejected_and_its_timeout_switches_the_vm_off() {
    // `docs/extensions.md`, "Commands and screens": `on_key` makes no host call and its declared timeout bounds the answer.
    let (_, mut yielded) = handling_key("coroutine.yield()");
    let Err(Error::TuiLua(message)) = run_on_key(&mut yielded, OnKeyInput::Key("esc")) else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("host call"), "{message}");

    let (clock, mut timed) = handling_key("ticked() return true");
    let result = run_on_key_advancing(&mut timed, clock, OnKeyInput::Paste("whole paste"), 50 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
    assert!(matches!(
        run_on_key(&mut timed, OnKeyInput::Text("later")),
        Err(Error::TuiOff)
    ));
}

/// A VM with the one command `ledger-diff`, timeout 100 ms, whose `run`
/// is `body`.
fn commanding(body: &str) -> (Arc<FakeClock>, TuiVm) {
    vm(&format!(
        "fiber.command('ledger-diff', {{ timeout = 100, run = function(input) {body} end }})"
    ))
}

/// The registered commands and rejections of `source`.
fn command_regs(source: &str) -> (Vec<TuiCommand>, Vec<CommandRejection>) {
    let (_, vm) = vm(source);
    (vm.commands(), vm.command_rejections())
}

/// Runs the `ledger-diff` command for session `s1` with `args`.
fn run_command(vm: &mut TuiVm, args: &str) -> Result<(), Error> {
    vm.run_command("ledger-diff", Some("s1"), args).map(|_| ())
}

/// Runs the `ledger-diff` command for session `s1`, moving the clock by
/// `by` from inside `ticked`: the handler has started, and the clock
/// moves only then.
fn run_command_advancing(
    vm: &mut TuiVm,
    clock: Arc<FakeClock>,
    args: &str,
    by: Duration,
) -> Result<(), Error> {
    vm.lua()
        .globals()
        .set(
            "ticked",
            vm.lua()
                .create_function(move |_, ()| {
                    tick(&clock, by);
                    Ok(())
                })
                .unwrap(),
        )
        .unwrap();
    vm.run_command("ledger-diff", Some("s1"), args).map(|_| ())
}

#[test]
fn command_registers_with_timeout_run_and_description() {
    let (commands, rejected) = command_regs(
        "fiber.command('ledger-diff', { timeout = 100, description = 'Diff the ledger row', \
         run = function() end })",
    );
    assert!(rejected.is_empty(), "{rejected:?}");
    // `docs/extensions.md`, "Commands and screens": `fiber.command` adds a command under its name with its description.
    assert_eq!(
        commands,
        vec![TuiCommand {
            name: "ledger-diff".to_owned(),
            description: "Diff the ledger row".to_owned(),
        }]
    );
}

#[test]
fn command_description_defaults_to_empty() {
    let (commands, rejected) =
        command_regs("fiber.command('ledger-diff', { timeout = 100, run = function() end })");
    assert!(rejected.is_empty(), "{rejected:?}");
    // `docs/extensions.md`, "Commands and screens": the description defaults to `""`.
    assert_eq!(
        commands,
        vec![TuiCommand {
            name: "ledger-diff".to_owned(),
            description: String::new(),
        }]
    );
}

#[test]
fn command_lists_both_registered_commands() {
    let (commands, rejected) = command_regs(
        "fiber.command('zulu', { timeout = 100, run = function() end })\n\
         fiber.command('alpha', { timeout = 100, run = function() end })",
    );
    assert!(rejected.is_empty(), "{rejected:?}");
    // `docs/extensions.md`, "Commands and screens": both registrations list.
    let names: BTreeSet<&str> = commands
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    assert_eq!(names, BTreeSet::from(["alpha", "zulu"]));
}

#[test]
fn command_with_a_non_string_name_is_rejected() {
    for name in ["5", "nil"] {
        let (commands, rejected) = command_regs(&format!(
            "fiber.command({name}, {{ timeout = 100, run = function() end }})"
        ));
        assert!(commands.is_empty(), "{name}: {commands:?}");
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed registration; the load continues.
        assert_eq!(rejected.len(), 1, "{name}: {rejected:?}");
        assert!(
            rejected[0].reason.contains("string"),
            "{name}: {rejected:?}"
        );
    }
}

#[test]
fn command_with_a_non_plain_name_is_rejected() {
    for name in [
        "''", "' '", "'a b'", "' a'", "'a '", "'a/b'", "'/x'", "'a:b'", "':'",
    ] {
        let (commands, rejected) = command_regs(&format!(
            "fiber.command({name}, {{ timeout = 100, run = function() end }})"
        ));
        assert!(commands.is_empty(), "{name}: {commands:?}");
        // `docs/extensions.md`, "Commands and screens": names are plain, so an empty name or one holding whitespace, `/` or `:` registers nothing.
        assert_eq!(rejected.len(), 1, "{name}: {rejected:?}");
        assert!(rejected[0].reason.contains("plain"), "{name}: {rejected:?}");
    }
}

#[test]
fn command_with_a_non_table_spec_is_rejected() {
    for spec in ["5", "nil", "'run'"] {
        let (commands, rejected) = command_regs(&format!("fiber.command('ledger-diff', {spec})"));
        assert!(commands.is_empty(), "{spec}: {commands:?}");
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed registration; the load continues.
        assert_eq!(rejected.len(), 1, "{spec}: {rejected:?}");
        assert!(rejected[0].reason.contains("table"), "{spec}: {rejected:?}");
    }
}

#[test]
fn command_with_a_missing_or_invalid_timeout_names_timeout() {
    for timeout in ["nil", "0", "-1", "1.5", "'100'"] {
        let (commands, rejected) = command_regs(&format!(
            "fiber.command('ledger-diff', {{ timeout = {timeout}, run = function() end }})"
        ));
        assert!(commands.is_empty(), "{timeout}: {commands:?}");
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed registration; the load continues.
        assert_eq!(rejected.len(), 1, "{timeout}: {rejected:?}");
        assert!(
            rejected[0].reason.contains("timeout"),
            "{timeout}: {rejected:?}"
        );
    }
    let (commands, rejected) =
        command_regs("fiber.command('ledger-diff', { run = function() end })");
    assert!(commands.is_empty());
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed registration; the load continues.
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].reason.contains("timeout"), "{rejected:?}");
}

#[test]
fn command_with_a_non_function_run_is_rejected() {
    for run in ["'yes'", "nil", "5"] {
        let (commands, rejected) = command_regs(&format!(
            "fiber.command('ledger-diff', {{ timeout = 100, run = {run} }})"
        ));
        assert!(commands.is_empty(), "{run}: {commands:?}");
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed registration; the load continues.
        assert_eq!(rejected.len(), 1, "{run}: {rejected:?}");
        assert!(rejected[0].reason.contains("run"), "{run}: {rejected:?}");
    }
}

#[test]
fn command_with_a_bad_description_is_rejected() {
    let (commands, rejected) = command_regs(
        "fiber.command('ledger-diff', { timeout = 100, run = function() end, description = 5 })",
    );
    assert!(commands.is_empty());
    // `docs/extensions.md`, "Commands and screens": the description is a single-line string.
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert!(rejected[0].reason.contains("description"), "{rejected:?}");
    let (commands, rejected) = command_regs(
        "fiber.command('ledger-diff', { timeout = 100, run = function() end, \
         description = 'first' .. '\\n' .. 'second' })",
    );
    assert!(commands.is_empty());
    // `docs/extensions.md`, "Commands and screens": the description is a single-line string.
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert!(rejected[0].reason.contains("description"), "{rejected:?}");
}

#[test]
fn command_accepts_builtin_names_at_this_layer() {
    let (commands, rejected) = command_regs(
        "fiber.command('quit', { timeout = 100, run = function() end })\n\
         fiber.command('reload', { timeout = 100, run = function() end })",
    );
    // `docs/extensions.md`, "Commands and screens": a TUI command never takes a built-in name, and the adapter records that rejection; the VM still registers the name.
    assert!(rejected.is_empty(), "{rejected:?}");
    assert_eq!(commands.len(), 2, "{commands:?}");
}

#[test]
fn command_second_registration_keeps_the_last() {
    let (clock, mut vm) = vm(
        "fiber.command('ledger-diff', { timeout = 100, description = 'old', \
         run = function() ticked() end })\n\
         fiber.command('ledger-diff', { timeout = 200, description = 'new', \
         run = function() ticked() end })",
    );
    // The last registration wins, as one table assignment overwrites the last.
    assert!(vm.command_rejections().is_empty());
    assert_eq!(
        vm.commands(),
        vec![TuiCommand {
            name: "ledger-diff".to_owned(),
            description: "new".to_owned(),
        }]
    );
    // The last timeout wins too: 150 ms finishes under the 200 ms timeout.
    assert!(run_command_advancing(&mut vm, clock, "", 150 * MS).is_ok());
}

#[test]
fn command_after_load_is_a_lua_error_and_registers_nothing() {
    let (_, mut vm) = notice("fiber.command('late', { timeout = 100, run = function() end })");
    let result = call(&mut vm, &json!({}));
    assert!(matches!(result, Err(Error::TuiLua(_))), "{result:?}");
    assert!(vm.commands().is_empty());
    assert!(vm.command_rejections().is_empty());
}

#[test]
fn command_receives_session_id_and_args() {
    // `docs/extensions.md`, "Commands and screens": `run` receives the session on screen and the text after the name.
    let (_, mut vm) = commanding(
        "if input.session_id ~= 's1' then error('session_id was ' .. tostring(input.session_id)) end\n\
         if input.args ~= 'fast' then error('args was ' .. tostring(input.args)) end",
    );
    run_command(&mut vm, "fast").unwrap();
    let (_, mut vm) = commanding("if input.args ~= '' then error('args was not empty') end");
    vm.run_command("ledger-diff", Some("s1"), "").unwrap();
}

#[test]
fn command_home_call_omits_the_session_id_key() {
    // `docs/extensions.md`, "Commands and screens": with no `session_id` key on home.
    let (_, mut vm) = commanding(
        "if input.session_id ~= nil then error('session_id was present') end\n\
         if input.args ~= '' then error('args was not empty') end",
    );
    vm.run_command("ledger-diff", None, "").unwrap();
}

#[test]
fn command_ignores_true_false_and_nil_returns() {
    // `docs/extensions.md`, "Commands and screens": its return value is ignored.
    for body in ["return true", "return false", "return nil", "return"] {
        let (_, mut vm) = commanding(body);
        assert!(run_command(&mut vm, "").is_ok(), "{body}");
    }
}

#[test]
fn command_wrong_shape_is_a_shape() {
    for body in ["return 5", "return 'done'", "return {}"] {
        let (_, mut vm) = commanding(body);
        assert!(
            matches!(run_command(&mut vm, ""), Err(Error::TuiShape(_))),
            "{body}"
        );
        // A wrong shape leaves the VM on.
        assert!(matches!(run_command(&mut vm, ""), Err(Error::TuiShape(_))));
    }
}

#[test]
fn command_lua_error_leaves_the_vm_on() {
    let (_, mut vm) = commanding("error('boom')");
    let Err(Error::TuiLua(message)) = run_command(&mut vm, "") else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("boom"), "{message}");
    assert!(matches!(run_command(&mut vm, ""), Err(Error::TuiLua(_))));
}

#[test]
fn command_host_call_is_rejected() {
    // `docs/extensions.md`, "Commands and screens": `run` makes no host call, as the key handler's does not.
    let (_, mut vm) = commanding("coroutine.yield()");
    let Err(Error::TuiLua(message)) = run_command(&mut vm, "") else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("host call"), "{message}");
    // A rejected host call is an error, not a switch-off: the VM stays on.
    assert!(matches!(run_command(&mut vm, ""), Err(Error::TuiLua(_))));
}

#[test]
fn command_deadline_boundary() {
    let source = "fiber.command('ledger-diff', { timeout = 100, run = function() ticked() end })";
    let (clock, mut early) = vm(source);
    assert!(run_command_advancing(&mut early, clock, "", 99 * MS).is_ok());
    let (clock, mut timed) = vm(source);
    let timed_out = run_command_advancing(&mut timed, clock, "", 100 * MS);
    // `docs/tui.md`, "When an extension fails": a handler that passes its timeout switches the extension off.
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
    let later = run_command(&mut timed, "");
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
    let (clock, mut past) = vm(source);
    let timed_out = run_command_advancing(&mut past, clock, "", 101 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
}

#[test]
fn command_unknown_name_is_a_noop() {
    let (_, mut vm) = commanding("return true");
    // Dispatch only calls winners, so a stale call is a no-op, never a notice.
    assert!(vm.run_command("nope", Some("s1"), "fast").is_ok());
    assert!(vm.command_rejections().is_empty());
    assert!(run_command(&mut vm, "").is_ok());
}

#[test]
fn command_rejections_are_taken_once() {
    let (_, vm) = vm("fiber.command(5, { timeout = 100, run = function() end })");
    assert_eq!(vm.command_rejections().len(), 1);
    // The loader reports each rejection once: a second take finds none.
    assert!(vm.command_rejections().is_empty());
}

/// A VM with the focus handler `body`, timeout 100 ms.
fn focusing(body: &str) -> (Arc<FakeClock>, TuiVm) {
    vm(&format!(
        "fiber.on_focus({{ timeout = 100, run = function(input) {body} end }})"
    ))
}

/// The focus rejections `source` records: the load succeeds, holding no registration.
fn focus_rejections(source: &str) -> Vec<FocusRejection> {
    let (_, vm) = vm(source);
    vm.focus_rejections()
}

/// Runs the focus handler for session `s1`.
fn focus(vm: &mut TuiVm) -> Result<(), Error> {
    vm.run_focus(Some("s1"))
}

/// Runs the focus handler for session `s1`, moving the clock by `by` from
/// inside `ticked`: the handler has started, and the clock moves only then.
fn focus_advancing(vm: &mut TuiVm, clock: Arc<FakeClock>, by: Duration) -> Result<(), Error> {
    vm.lua()
        .globals()
        .set(
            "ticked",
            vm.lua()
                .create_function(move |_, ()| {
                    tick(&clock, by);
                    Ok(())
                })
                .unwrap(),
        )
        .unwrap();
    vm.run_focus(Some("s1"))
}

#[test]
fn focus_registers_with_timeout_and_run() {
    let rejected = focus_rejections(
        "fiber.on_focus({ timeout = 100, run = function(input) seen = input.session_id end })",
    );
    // `docs/extensions.md`, "Commands and screens": one well-formed registration loads with no rejection.
    assert!(rejected.is_empty(), "{rejected:?}");
    let (_, mut vm) = focusing("seen = input.session_id");
    focus(&mut vm).expect("the focus run answers");
    let seen: String = vm.lua().globals().get("seen").expect("the handler ran");
    assert_eq!(seen, "s1");
}

#[test]
fn focus_rejects_a_non_table_spec() {
    for spec in ["5", "nil", "'run'"] {
        let rejected = focus_rejections(&format!("fiber.on_focus({spec})"));
        // `docs/extensions.md`, "Commands and screens": one rejection per malformed registration; the load continues.
        assert_eq!(rejected.len(), 1, "{spec}: {rejected:?}");
        assert!(rejected[0].reason.contains("table"), "{spec}: {rejected:?}");
        let (_, mut vm) = vm(&format!("fiber.on_focus({spec})"));
        assert!(vm.run_focus(Some("s1")).is_ok(), "{spec}");
    }
}

#[test]
fn focus_rejects_a_missing_or_bad_timeout() {
    for spec in [
        "{}",
        "{ run = function() end }",
        "{ timeout = 0, run = function() end }",
        "{ timeout = -1, run = function() end }",
        "{ timeout = 1.5, run = function() end }",
        "{ timeout = '100', run = function() end }",
    ] {
        let rejected = focus_rejections(&format!("fiber.on_focus({spec})"));
        // `docs/extensions.md`, "Commands and screens": the timeout is whole milliseconds above 0.
        assert_eq!(rejected.len(), 1, "{spec}: {rejected:?}");
        assert!(
            rejected[0].reason.contains("timeout"),
            "{spec}: {rejected:?}"
        );
        let (_, mut vm) = vm(&format!("fiber.on_focus({spec})"));
        assert!(vm.run_focus(Some("s1")).is_ok(), "{spec}");
    }
}

#[test]
fn focus_rejects_a_non_function_run() {
    for spec in [
        "{ timeout = 100 }",
        "{ timeout = 100, run = 'yes' }",
        "{ timeout = 100, run = nil }",
    ] {
        let rejected = focus_rejections(&format!("fiber.on_focus({spec})"));
        // `docs/extensions.md`, "Commands and screens": `run` is a function.
        assert_eq!(rejected.len(), 1, "{spec}: {rejected:?}");
        assert!(rejected[0].reason.contains("run"), "{spec}: {rejected:?}");
        let (_, mut vm) = vm(&format!("fiber.on_focus({spec})"));
        assert!(vm.run_focus(Some("s1")).is_ok(), "{spec}");
    }
}

#[test]
fn focus_second_call_keeps_the_first() {
    let source = "fiber.on_focus({ timeout = 100, run = function() first = true end })\n\
         fiber.on_focus({ timeout = 100, run = function() second = true end })";
    let rejected = focus_rejections(source);
    // `docs/extensions.md`, "Commands and screens": a second call records one rejection and is skipped.
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert!(rejected[0].reason.contains("twice"), "{rejected:?}");
    let (_, mut vm) = vm(source);
    focus(&mut vm).expect("the focus run answers");
    let globals = vm.lua().globals();
    assert!(globals.get::<bool>("first").expect("the first handler ran"));
    assert!(
        globals
            .get::<Option<bool>>("second")
            .expect("the read answers")
            .is_none()
    );
}

#[test]
fn focus_receives_only_the_session_id() {
    let (_, mut vm) = focusing("seen = input.session_id");
    focus(&mut vm).expect("the focus run answers");
    let seen: String = vm.lua().globals().get("seen").expect("the handler ran");
    assert_eq!(seen, "s1");
}

#[test]
fn focus_none_omits_the_session_id() {
    let (_, mut vm) = focusing("seen = input.session_id");
    vm.run_focus(None).expect("the home run answers");
    // Home sends no `session_id` key and Lua reads nil: no previous
    // session's identity is reused.
    let seen: Option<String> = vm.lua().globals().get("seen").expect("the read answers");
    assert!(seen.is_none());
}

#[test]
fn focus_ignores_true_false_and_nil() {
    for body in ["return true", "return false", "return nil", "return"] {
        let (_, mut vm) = focusing(body);
        focus(&mut vm).expect("the return is ignored");
    }
}

#[test]
fn focus_wrong_shape_is_a_shape_error() {
    for body in ["return 5", "return 'handled'", "return {}"] {
        let (_, mut vm) = focusing(body);
        // RULING-2720-7 Q3 pattern: any other value is the existing wrong-shape failure.
        assert!(matches!(focus(&mut vm), Err(Error::TuiShape(_))), "{body}");
        // A wrong shape leaves the VM on.
        assert!(matches!(focus(&mut vm), Err(Error::TuiShape(_))), "{body}");
    }
}

#[test]
fn focus_lua_error_is_a_lua_error() {
    let (_, mut vm) = focusing("error('boom')");
    let Err(Error::TuiLua(message)) = focus(&mut vm) else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("boom"), "{message}");
    // An error leaves the VM on.
    assert!(matches!(focus(&mut vm), Err(Error::TuiLua(_))));
}

#[test]
fn focus_rejected_yield_names_the_host_call() {
    let (_, mut vm) = focusing("coroutine.yield({}, 'drive', {})");
    let Err(Error::TuiLua(message)) = focus(&mut vm) else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("host.drive"), "{message}");
    // A rejected host call is an error, not a switch-off: the VM stays on.
    assert!(matches!(focus(&mut vm), Err(Error::TuiLua(_))));
    let (_, mut bare) = focusing("coroutine.yield()");
    let Err(Error::TuiLua(message)) = focus(&mut bare) else {
        panic!("expected a Lua error");
    };
    assert!(message.contains("host call"), "{message}");
}

#[test]
fn focus_non_http_host_call_fails() {
    let (_, mut vm) = focusing("host.fs.read('x')");
    // RULING-2720-10: `on_focus` may call `host.http`; any other host call raises a Lua error.
    assert!(matches!(focus(&mut vm), Err(Error::TuiLua(_))));
    assert!(matches!(focus(&mut vm), Err(Error::TuiLua(_))));
}

#[test]
fn focus_http_suspends_for_the_reply() {
    use fakes::{Deadline, MUST_SUCCEED_WITHIN, ProviderServer, Response};
    let server =
        ProviderServer::start([Response::status(200, "hello")]).expect("the server starts");
    let url = server.url();
    let (_, mut vm) = vm(&format!(
        "fiber.on_focus({{ timeout = 500, run = function(input) \
         local res = host.http({{url = '{url}'}}) seen = res.body .. ':' .. res.status end }})"
    ));
    focus(&mut vm).expect("the focus run answers");
    // The one wall-clock wait: the loopback answer lands at once.
    assert!(
        server.await_requests(1, Deadline::after(MUST_SUCCEED_WITHIN)),
        "the request arrived"
    );
    let seen: String = vm
        .lua()
        .globals()
        .get("seen")
        .expect("the reply reached Lua");
    assert_eq!(seen, "hello:200");
    assert_eq!(server.requests().len(), 1);
    assert_eq!(vm.last_http_bound(), Some(500 * MS));
}

#[test]
fn focus_http_bound_pins_the_computed_form() {
    use crate::lua::http_bound;
    use contract::clock::Clock;
    let clock = FakeClock::new();
    let start = clock.now();
    // A fresh start returns the declared timeout.
    assert_eq!(http_bound(100 * MS, start + 100 * MS, start), 100 * MS);
    // Near the deadline the bound is the declared timeout, not the grace.
    tick(&clock, 90 * MS);
    assert_eq!(
        http_bound(100 * MS, start + 100 * MS, clock.now()),
        100 * MS
    );
    // The grace is one second past the deadline, per the doc bound.
    assert_eq!(http_bound(5000 * MS, start + 100 * MS, start), 1100 * MS);
    // Far past the abandon point the bound fails fast at zero.
    tick(&clock, 5000 * MS);
    assert_eq!(
        http_bound(100 * MS, start + 100 * MS, clock.now()),
        Duration::ZERO
    );
}

#[test]
fn focus_http_bound_caps_a_near_deadline_request() {
    // RULING-2720-15 bound proof: single-threaded and fake-clock-only. The
    // clock moves only inside `ticked`, once the handler has started; no
    // thread is spawned and no real transfer happens. The callback declares
    // 2000 ms and the yield declares a 2000 ms request timeout, but the
    // drive caps the transfer at the time left to the deadline plus the 1 s
    // grace: min(2000, 10 + 1000) = 1010. A forwarder would record the
    // declared 2000.
    let (clock, mut vm) = vm(
        "fiber.on_focus({ timeout = 2000, run = function(input) ticked() \
         host.http({url = 'http://example.test', timeout = 2000}) end })",
    );
    let requests = Rc::new(std::cell::RefCell::new(Vec::new()));
    vm.set_focus_perform_stub({
        let requests = Rc::clone(&requests);
        move |request| {
            requests.borrow_mut().push(request.timeout);
            crate::host::Reply::Http(Ok((200, b"ok".to_vec())))
        }
    });
    focus_advancing(&mut vm, clock, 1990 * MS).expect("a before-deadline yield answers");
    assert_eq!(vm.last_http_bound(), Some(1010 * MS));
    assert_eq!(*requests.borrow(), vec![Some(1010 * MS)]);
}

#[test]
fn focus_past_deadline_yield_trips_before_perform() {
    // RULING-2720-15 trip proof: single-threaded and fake-clock-only.
    // `ticked` moves the clock past the deadline before the `http` yield,
    // so the post-resume check trips first: no bound is recorded and the
    // stub never runs. That order is the fail-closed pin: a past-deadline
    // yield is never acted on. No thread is spawned and no real transfer
    // happens.
    let (clock, mut vm) = vm(
        "fiber.on_focus({ timeout = 100, run = function(input) ticked() \
         host.http({url = 'http://example.test', timeout = 2000}) end })",
    );
    let calls = Rc::new(std::cell::RefCell::new(0));
    vm.set_focus_perform_stub({
        let calls = Rc::clone(&calls);
        move |_| {
            *calls.borrow_mut() += 1;
            crate::host::Reply::Http(Ok((200, b"ok".to_vec())))
        }
    });
    let result = focus_advancing(&mut vm, clock, 150 * MS);
    assert!(matches!(result, Err(Error::TuiTimeout)), "{result:?}");
    assert_eq!(vm.last_http_bound(), None);
    assert_eq!(*calls.borrow(), 0);
    let later = focus(&mut vm);
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
}

#[test]
fn focus_deadline_at_99_100_101() {
    let source = "fiber.on_focus({ timeout = 100, run = function() ticked() end })";
    let (clock, mut early) = vm(source);
    focus_advancing(&mut early, clock, 99 * MS).expect("99 ms in answers");
    let (clock, mut timed) = vm(source);
    let timed_out = focus_advancing(&mut timed, clock, 100 * MS);
    // `docs/tui.md`, "When an extension fails": a handler that passes its timeout switches the extension off.
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
    let later = focus(&mut timed);
    assert!(matches!(later, Err(Error::TuiOff)), "{later:?}");
    let (clock, mut past) = vm(source);
    let timed_out = focus_advancing(&mut past, clock, 101 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
}

#[test]
fn focus_timeout_switches_off_across_handlers() {
    let source = "fiber.key('ctrl+o', { timeout = 100, run = function() return true end })\n\
         fiber.on_focus({ timeout = 100, run = function() ticked() end })";
    let (clock, mut vm) = vm(source);
    let timed_out = focus_advancing(&mut vm, clock, 100 * MS);
    assert!(matches!(timed_out, Err(Error::TuiTimeout)), "{timed_out:?}");
    // One shared off latch: a later key run answers switched-off too.
    assert!(matches!(run(&mut vm, "ctrl+o"), Err(Error::TuiOff)));
}

#[test]
fn focus_without_registration_is_a_noop() {
    let (_, mut vm) = notice("return { { { text = 'ok' } } }");
    assert!(vm.run_focus(Some("s1")).is_ok());
    assert!(vm.run_focus(None).is_ok());
    assert!(vm.focus_rejections().is_empty());
}

#[test]
fn focus_rejections_are_taken_once() {
    let (_, vm) = vm("fiber.on_focus(5)");
    assert_eq!(vm.focus_rejections().len(), 1);
    // The loader reports each rejection once: a second take finds none.
    assert!(vm.focus_rejections().is_empty());
}

#[test]
fn timeout_accessors_preserve_declared_bounds() {
    let (_, vm) = vm(
        "fiber.slot('error_line', { timeout = 100, render = function() return {} end, \
         on_click = { timeout = 37, run = function() return true end } })\n\
         fiber.slot('home', { timeout = 100, render = function() return {} end })\n\
         fiber.command('do-work', { timeout = 41, run = function() end })\n\
         fiber.on_focus({ timeout = 43, run = function() end })",
    );

    assert_eq!(TuiVm::load_timeout(), crate::lua::LOAD_TIMEOUT);
    assert_eq!(
        vm.click_timeouts(),
        std::collections::BTreeMap::from([("error_line".to_owned(), Duration::from_millis(37))])
    );
    assert_eq!(
        vm.command_timeouts(),
        std::collections::BTreeMap::from([("do-work".to_owned(), Duration::from_millis(41))])
    );
    assert_eq!(vm.focus_timeout(), Some(Duration::from_millis(43)));
}

#[test]
fn a_command_can_open_its_registered_view() {
    let (_, mut vm) = vm(
        "fiber.slot('view:inspector', { timeout = 100, render = function() return {} end })\n\
         fiber.command('inspect', { timeout = 100, run = function() \
         return { open = 'view:inspector', value = { title = 'Run' } } end })",
    );

    let result = vm.run_command("inspect", Some("s1"), "").unwrap();
    assert_eq!(
        result,
        TuiHandlerResult::Open {
            slot: "view:inspector".to_owned(),
            value: json!({"title": "Run"}),
        }
    );
}

#[test]
fn a_key_can_open_its_registered_overlay() {
    let (_, mut vm) = vm(
        "fiber.slot('overlay:prompt', { timeout = 100, render = function() return {} end })\n\
         fiber.key('ctrl+o', { timeout = 100, run = function() return \
         { open = 'overlay:prompt', value = { text = 'Confirm?', items = { 1, true } } } end })",
    );

    assert_eq!(
        vm.run_key("ctrl+o", "s1").unwrap(),
        TuiHandlerResult::Open {
            slot: "overlay:prompt".to_owned(),
            value: json!({"text": "Confirm?", "items": [1, true]}),
        }
    );
}

#[test]
fn an_on_key_handler_can_open_its_registered_view() {
    let (_, mut vm) = vm(
        "fiber.slot('view:inspector', { timeout = 100, render = function() return {} end, \
         on_key = { timeout = 50, run = function() return \
         { open = 'view:inspector', value = { title = 'Run', count = 3 } } end } })",
    );

    assert_eq!(
        vm.run_on_key("view:inspector", OnKeyInput::Key("enter"), Some("s1"))
            .unwrap(),
        TuiHandlerResult::Open {
            slot: "view:inspector".to_owned(),
            value: json!({"title": "Run", "count": 3}),
        }
    );
}

#[test]
fn a_click_handler_can_open_its_registered_overlay() {
    let (_, mut vm) = vm(
        "fiber.slot('view:inspector', { timeout = 100, render = function() return {} end })\n\
         fiber.slot('overlay:prompt', { timeout = 100, render = function() return {} end, \
         on_click = { timeout = 50, run = function() return \
         { open = 'overlay:prompt', value = { confirmed = true, count = 2 } } end } })",
    );

    assert_eq!(
        vm.run_click("overlay:prompt", "yes", Some("s1")).unwrap(),
        TuiHandlerResult::Open {
            slot: "overlay:prompt".to_owned(),
            value: json!({"confirmed": true, "count": 2}),
        }
    );
}

#[test]
fn callback_open_tables_must_be_exact_and_name_a_registered_extension_view() {
    for body in [
        "return { open = 'view:missing', value = {} }",
        "return { open = 'error_line', value = {} }",
        "return { open = 5, value = {} }",
        "return { open = 'view:inspector' }",
        "return { open = 'view:inspector', value = false }",
        "return { open = 'view:inspector', value = {}, extra = true }",
        "return { [1] = true, open = 'view:inspector', value = {} }",
        "return { close = true }",
    ] {
        let source = format!(
            "fiber.slot('view:inspector', {{ timeout = 100, render = function() return {{}} end }})\nfiber.slot('error_line', {{ timeout = 100, render = function() return {{}} end }})\nfiber.command('inspect', {{ timeout = 100, run = function() {body} end }})"
        );
        let (_, mut vm) = vm(&source);
        assert!(
            matches!(
                vm.run_command("inspect", Some("s1"), ""),
                Err(Error::TuiShape(_))
            ),
            "{body}"
        );
    }
}

#[test]
fn close_tables_are_limited_to_their_registered_view_handlers() {
    let (_, mut view_vm) = vm(
        "fiber.slot('view:inspector', { timeout = 100, render = function() return {} end, on_key = { timeout = 50, run = function() return { close = true } end }, on_click = { timeout = 50, run = function() return { close = true } end } })",
    );

    assert_eq!(
        view_vm
            .run_on_key("view:inspector", OnKeyInput::Key("esc"), Some("s1"))
            .unwrap(),
        TuiHandlerResult::Close
    );
    assert_eq!(
        view_vm
            .run_click("view:inspector", "close", Some("s1"))
            .unwrap(),
        TuiHandlerResult::Close
    );

    let (_, mut builtin) = vm(
        "fiber.slot('input_box', { timeout = 100, render = function() return {} end, on_key = { timeout = 50, run = function() return { close = true } end } })",
    );
    assert!(matches!(
        builtin.run_on_key("input_box", OnKeyInput::Key("esc"), Some("s1")),
        Err(Error::TuiShape(_))
    ));

    let (_, mut key) = vm(
        "fiber.slot('view:inspector', { timeout = 100, render = function() return {} end })\nfiber.key('ctrl+x', { timeout = 50, run = function() return { close = true } end })",
    );
    assert!(matches!(
        key.run_key("ctrl+x", "s1"),
        Err(Error::TuiShape(_))
    ));
}
