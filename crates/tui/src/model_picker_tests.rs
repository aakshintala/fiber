//! Tests for the model picker's state: the rows in scope, the preselected
//! chips, and the movement clamps. The app's keys are tested beside them.

use super::filter::matches_left_out;
use super::{
    Choice, Fresh, Mode, ModelPicker, PickerCtx, PickerView, RowAt, age, command_args, preselect,
    price_text, rebuild_cost, saves, scoped_save, shown_in, start_args, visible,
};
use crate::catalogue::{Catalogue, LeftOutGroup, LeftOutModel, LoggedOutProvider, ModelEntry};
use crate::keys::Key;
use contract::commands::ModelArgs;

fn entry(
    reference: &str,
    levels: &[&str],
    default: Option<&str>,
    configured: Option<&str>,
) -> ModelEntry {
    let (provider, id) = reference.split_once('/').unwrap();
    ModelEntry {
        recommended: false,
        reference: reference.to_owned(),
        provider: provider.to_owned(),
        id: id.to_owned(),
        levels: levels.iter().map(|level| (*level).to_owned()).collect(),
        default_level: default.map(str::to_owned),
        configured: configured.map(str::to_owned),
        roles: Vec::new(),
        is_new: false,
        name: None,
        price: None,
    }
}

/// The catalogue's `n`th entry.
fn at(models: &[ModelEntry], n: usize) -> &ModelEntry {
    models.get(n).unwrap_or_else(|| panic!("entry {n}"))
}

/// Five models over two providers, in catalogue order.
fn catalogue() -> Vec<ModelEntry> {
    vec![
        entry("acme/m1", &["low", "high"], Some("high"), None),
        entry("acme/m2", &["low", "high"], Some("low"), Some("high")),
        entry("zeta/z1", &[], None, None),
        entry("zeta/z2", &["low"], Some("low"), Some("high")),
        entry("zeta/z3", &["low", "high"], Some("max"), None),
    ]
}

/// The draw context: no prompt size, the wall time `wall_ms`, and the
/// on-screen model `current`.
fn ctx(usage: Option<u64>, wall_ms: u64, current: Option<&str>) -> PickerCtx<'_> {
    PickerCtx {
        usage,
        wall_ms,
        spinner: "⠋",
        current,
        home_only: None,
    }
}

/// `picker`'s view with no prompt size, at wall time 0, and no current
/// model.
fn view_of(picker: &ModelPicker) -> PickerView {
    picker
        .view(&ctx(None, 0, None))
        .expect("the picker is open")
}

#[test]
fn first_run_picker_has_no_choice_until_explicit_navigation() {
    // `docs/tui.md`, "First run": the first-run picker opens with no row
    // chosen; `docs/tui.md`, "The model picker": Enter with no row
    // focused does nothing until ↓ focuses one.
    let mut picker = ModelPicker::default();
    picker.catalogue.models = vec![entry("acme/only", &[], None, None)];
    picker.open(Mode::Choose, None);
    picker.unselect_for_first_run();

    assert_eq!(view_of(&picker).focused, None);
    assert_eq!(picker.choice(false), None);

    picker.move_row(1);
    assert!(picker.choice(false).is_some());
}

#[test]
// Up/Down wrap past either end (`docs/tui.md`, "Swapped views").
fn arrows_wrap_over_model_stops_only() {
    let mut picker = ModelPicker::default();
    picker.catalogue.models = catalogue();
    picker.open(Mode::Choose, None);
    picker.open.as_mut().unwrap().selected = 4;
    picker.move_row(1);
    assert_eq!(picker.focus(), Some(super::install::Stop::Model(0)));
    picker.move_row(-1);
    assert_eq!(picker.focus(), Some(super::install::Stop::Model(4)));
}

#[test]
fn rows_group_by_provider_in_catalogue_order() {
    let models = catalogue();
    assert_eq!(visible(&models, &[], false), [0, 1, 2, 3, 4]);
}

#[test]
fn scoped_shows_only_listed_models_until_show_all() {
    let models = catalogue();
    let scoped = [
        "acme/m1".to_owned(),
        "zeta/z3".to_owned(),
        "gone/x".to_owned(),
    ];
    assert_eq!(visible(&models, &scoped, false), [0, 4]);
    assert_eq!(visible(&models, &scoped, true), [0, 1, 2, 3, 4]);
}

#[test]
fn an_empty_scoped_list_shows_every_model() {
    let models = catalogue();
    assert_eq!(visible(&models, &[], true), [0, 1, 2, 3, 4]);
}

#[test]
fn a_scoped_list_with_nothing_installed_lists_no_rows_until_show_all() {
    let models = catalogue();
    let scoped = ["gone/x".to_owned()];
    assert!(visible(&models, &scoped, false).is_empty());
    assert_eq!(visible(&models, &scoped, true), [0, 1, 2, 3, 4]);
}

#[test]
fn thinking_inserts_the_current_model_in_catalogue_order_without_duplicates() {
    let models = catalogue();
    let scoped = ["acme/m1".to_owned(), "zeta/z2".to_owned()];
    let rows = shown_in(
        &models,
        &scoped,
        false,
        Mode::Thinking,
        Some(&("zeta/z1".to_owned(), None)),
        "",
    );
    assert_eq!(rows, [0, 2, 3]);

    let scoped = ["acme/m1".to_owned(), "acme/m2".to_owned()];
    let rows = shown_in(
        &models,
        &scoped,
        false,
        Mode::Thinking,
        Some(&("zeta/z3".to_owned(), None)),
        "",
    );
    assert_eq!(rows, [0, 1, 4]);

    let scoped = [
        "acme/m1".to_owned(),
        "zeta/z1".to_owned(),
        "zeta/z2".to_owned(),
    ];
    let rows = shown_in(
        &models,
        &scoped,
        false,
        Mode::Thinking,
        Some(&("zeta/z1".to_owned(), None)),
        "",
    );
    assert_eq!(rows, [0, 2, 3]);
}

#[test]
fn the_on_screen_model_preselects_its_level() {
    let models = catalogue();
    // The current level, when the model declares it.
    assert_eq!(
        preselect(at(&models, 0), Some(("acme/m1", Some("low")))),
        Some(0)
    );
    // Unset, the row falls to its configured level, then its default.
    assert_eq!(preselect(at(&models, 0), Some(("acme/m1", None))), Some(1));
    assert_eq!(preselect(at(&models, 1), Some(("acme/m2", None))), Some(1));
}

#[test]
fn other_rows_preselect_configured_then_default() {
    let models = catalogue();
    // Declared configured levels win over the default.
    assert_eq!(preselect(at(&models, 1), None), Some(1));
    // An undeclared configured level falls to the default without a notice.
    assert_eq!(preselect(at(&models, 3), None), Some(0));
    // Without either, the default wins.
    assert_eq!(
        preselect(
            &entry("acme/m9", &["low", "high"], Some("high"), None),
            None
        ),
        Some(1)
    );
    // Without any of them, no chip.
    assert_eq!(
        preselect(&entry("acme/m9", &["low", "high"], None, None), None),
        None
    );
}

#[test]
fn a_model_with_no_levels_has_no_chip() {
    let models = catalogue();
    assert_eq!(preselect(at(&models, 2), None), None);
    assert_eq!(
        preselect(at(&models, 2), Some(("zeta/z1", Some("high")))),
        None
    );
}

#[test]
fn the_selection_stays_on_its_model_across_the_toggle() {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        scoped: vec!["acme/m1".to_owned(), "zeta/z3".to_owned()],
        ..ModelPicker::default()
    };
    let selected = |picker: &ModelPicker| {
        picker
            .open
            .as_ref()
            .map(|open| picker.catalogue.models[open.selected].reference.clone())
    };
    picker.open(Mode::Choose, None);
    picker.move_row(1);
    assert_eq!(selected(&picker).as_deref(), Some("zeta/z3"));
    picker.toggle_show_all();
    assert_eq!(selected(&picker).as_deref(), Some("zeta/z3"));
    picker.move_row(10);
    picker.toggle_show_all();
    // `zeta/z3` is still shown, so the selection stays; off the list it
    // would move to the first row.
    assert_eq!(selected(&picker).as_deref(), Some("zeta/z3"));
}

#[test]
fn move_chip_from_no_chip_takes_the_near_end_and_marks_touched() {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    // `zeta/z3` declares levels but preselects none.
    picker.scoped = vec!["zeta/z3".to_owned()];
    picker.open(Mode::Choose, None);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.selected, 4);
    assert_eq!(open.chips.get(4).copied().flatten(), None);
    picker.move_chip(1);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.chips.get(4).copied().flatten(), Some(0));
    assert!(open.touched.get(4).copied().unwrap_or(false));
    picker.open(Mode::Choose, None);
    picker.move_chip(-1);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.chips.get(4).copied().flatten(), Some(1));
}

#[test]
fn move_chip_on_a_model_with_no_levels_does_nothing() {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.scoped = vec!["zeta/z1".to_owned()];
    picker.open(Mode::Choose, None);
    picker.move_chip(1);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.chips.get(2).copied().flatten(), None);
    assert!(!open.touched.get(2).copied().unwrap_or(true));
}

#[test]
fn toggle_moves_the_selection_to_the_first_row_when_its_model_hides() {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        scoped: vec!["acme/m1".to_owned()],
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    picker.toggle_show_all();
    picker.move_row(2);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(2));
    picker.toggle_show_all();
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
}

/// An open picker over `models`: the selection on the first row.
fn open_over(models: Vec<ModelEntry>) -> ModelPicker {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models,
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    picker
}

#[test]
fn a_replacement_inserting_before_the_selection_keeps_its_model() {
    let mut picker = open_over(catalogue());
    picker.move_row(1);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(picker.catalogue.models[open.selected].reference, "acme/m2");
    let mut models = vec![entry("acme/m0", &["low"], Some("low"), None)];
    models.extend(catalogue());
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models,
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    // The selection follows `acme/m2` past the inserted row.
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.selected, 2);
    assert_eq!(picker.catalogue.models[open.selected].reference, "acme/m2");
    // A newly discovered row preselects its default level, and an
    // untouched row keeps its preselection.
    assert_eq!(open.chips.first().copied().flatten(), Some(0));
    assert_eq!(open.chips.get(2).copied().flatten(), Some(1));
}

#[test]
fn a_replacement_removing_the_selected_model_clamps() {
    // The selected last row answered away: the selection clamps to the
    // new last row.
    let mut picker = open_over(catalogue());
    picker.move_row(4);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(4));
    let mut models = catalogue();
    models.pop();
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models,
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.selected, 3);
    assert_eq!(picker.catalogue.models[open.selected].reference, "zeta/z2");
    // A removed middle row clamps the index into the answered list.
    let mut picker = open_over(catalogue());
    picker.move_row(1);
    let mut models = catalogue();
    models.remove(1);
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models,
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.selected, 1);
    assert_eq!(picker.catalogue.models[open.selected].reference, "zeta/z1");
}

#[test]
fn chips_follow_the_level_name_across_a_replacement() {
    let mut picker = open_over(catalogue());
    // Touch `acme/m1` on `low`: its chip sits at index 0.
    picker.move_chip(-1);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.chips.first().copied().flatten(), Some(0));
    // The replacement reorders both rows' levels: the touched chip
    // follows `low` to index 1, while untouched `acme/m2` follows its
    // configured `high` to index 0.
    let mut models = catalogue();
    models[0].levels = vec!["high".to_owned(), "low".to_owned()];
    models[1].levels = vec!["high".to_owned(), "low".to_owned()];
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models,
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.chips.first().copied().flatten(), Some(1));
    assert_eq!(open.chips.get(1).copied().flatten(), Some(0));
    assert!(open.touched.first().copied().unwrap_or(false));
    assert!(!open.touched.get(1).copied().unwrap_or(true));
}

#[test]
fn an_open_before_the_first_answer_preselects_the_current_model() {
    let mut picker = ModelPicker::default();
    picker.open(Mode::Choose, Some(("acme/m2", Some("low"))));
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    let open = picker.open.as_ref().unwrap();
    assert_eq!(picker.catalogue.models[open.selected].reference, "acme/m2");
    // The current level wins over the row's configured one; the other
    // rows preselect as usual.
    assert_eq!(open.chips.get(1).copied().flatten(), Some(0));
    assert_eq!(open.chips.first().copied().flatten(), Some(1));
}

#[test]
fn page_keys_move_by_the_height_less_one_clamped() {
    let mut picker = open_over(catalogue());
    // A page is the height less one, as the list moves.
    picker.move_page(&Key::PageDown, 3);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(2));
    picker.move_page(&Key::PageDown, 3);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(4));
    picker.move_page(&Key::PageUp, 3);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(2));
    picker.move_page(&Key::PageUp, 3);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // A one-row page still moves by one.
    picker.move_page(&Key::PageDown, 1);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
    // Any other key leaves the selection where it was.
    picker.move_page(&Key::Enter, 3);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
}

#[test]
fn page_keys_do_nothing_closed_empty_or_without_height() {
    let mut closed = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    closed.move_page(&Key::PageDown, 3);
    assert!(closed.open.is_none());

    // A scope matching nothing lists no rows to page over.
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        scoped: vec!["gone/x".to_owned()],
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    picker.move_page(&Key::PageDown, 3);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));

    // With no height nothing moves.
    let mut picker = open_over(catalogue());
    picker.move_page(&Key::PageDown, 0);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
}

#[test]
fn the_status_says_reading_until_the_first_answer() {
    let mut picker = open_over(Vec::new());
    // Opening asks `Stale`, so a read is owed.
    assert_eq!(
        view_of(&picker).status,
        ["Reading the model lists…".to_owned()]
    );
    // Taken but unanswered, a read is out: still reading.
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    assert_eq!(
        view_of(&picker).status,
        ["Reading the model lists…".to_owned()]
    );
    // A running refresh beside a catalogue shows on its own line.
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    assert_eq!(picker.take_read(), None);
    picker.refresh();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Every));
    assert_eq!(view_of(&picker).status, ["refreshing…".to_owned()]);
    picker.store(Err("gone".to_owned()));
    assert!(view_of(&picker).status.is_empty());
}

#[test]
fn a_read_error_with_no_catalogue_shows_the_error() {
    let mut picker = open_over(Vec::new());
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.store(Err("the lists could not be read".to_owned()));
    assert_eq!(
        view_of(&picker).status,
        ["the lists could not be read".to_owned()]
    );
    // With a catalogue kept, the error shows as a notice instead: the
    // app pushes it, so the view says nothing.
    let mut picker = open_over(catalogue());
    picker.store(Err("the lists could not be read".to_owned()));
    assert!(view_of(&picker).status.is_empty());
}

#[test]
fn an_answered_empty_catalogue_names_the_install() {
    let mut picker = open_over(Vec::new());
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.store(Ok(Catalogue::default()));
    assert_eq!(
        view_of(&picker).status,
        ["No models. Install a provider: fiber extension install <name>.".to_owned()]
    );
}

#[test]
fn frame_row_clicks_select_without_choosing() {
    let mut models = catalogue();
    models[0].roles = vec!["review".to_owned()];
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models,
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        scoped: vec!["acme/m1".to_owned(), "zeta/z3".to_owned()],
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    // Layout rows: 0 the filter, 1 the buttons, 2 the `acme` heading,
    // 3 `acme/m1` with its roles cell, 4 the `zeta` heading, 5 `zeta/z3`.
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // A heading selects nothing.
    picker.select_frame_row(2);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // The filter and the buttons rows select nothing either.
    picker.select_frame_row(0);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    picker.select_frame_row(1);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // A model row is a selection stop.
    picker.select_frame_row(5);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(4));
    // The refresh button asks `Every`; the scope line toggles.
    let _ = picker.click_cell(1, 0);
    assert_eq!(picker.want, Some(crate::catalogue::Refresh::Every));
    assert!(picker.open.as_ref().is_some_and(|open| !open.show_all));
    let _ = picker.click_cell(1, 1);
    assert!(picker.open.as_ref().is_some_and(|open| open.show_all));
}

#[test]
fn the_first_chip_click_follows_the_roles_cell() {
    let mut model = entry("acme/m1", &["low", "high"], None, None);
    model.roles.push("review".to_owned());
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: vec![model],
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    // The roles take cell 1, so the first chip is cell 2: choosing it
    // carries `low`, picked out.
    let choice = picker.click_cell(3, 2).expect("the first chip chooses");
    assert_eq!(choice.reference, "acme/m1");
    assert_eq!(choice.level.as_deref(), Some("low"));
    assert!(choice.level_chosen);
}

#[test]
fn each_chip_click_advances_one_cell() {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: vec![entry("acme/m1", &["low", "high"], None, None)],
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    // With no roles the chips start at cell 1: cell 2 is `high`.
    let choice = picker.click_cell(3, 2).expect("the second chip chooses");
    assert_eq!(choice.level.as_deref(), Some("high"));
    assert!(choice.level_chosen);
}

/// A choice of `reference` at `level`, picked out or not.
fn choice(reference: &str, level: Option<&str>, level_chosen: bool) -> Choice {
    Choice {
        reference: reference.to_owned(),
        level: level.map(str::to_owned),
        level_chosen,
        save_model: true,
        session_only: false,
    }
}

#[test]
fn saves_are_model_then_thinking_when_a_level_was_chosen() {
    assert_eq!(
        saves(&choice("acme/m1", Some("high"), true)),
        [
            ("model".to_owned(), "acme/m1".to_owned()),
            ("models.\"acme/m1\".thinking".to_owned(), "high".to_owned()),
        ]
    );
}

#[test]
fn an_untouched_chip_saves_model_only() {
    // The chip's level rides the command, but without `level_chosen`
    // only the model is saved.
    assert_eq!(
        saves(&choice("acme/m1", Some("high"), false)),
        [("model".to_owned(), "acme/m1".to_owned())]
    );
}

#[test]
fn a_chip_moved_away_and_back_still_saves_the_level() {
    // Touching marks the row: moving back onto the preselected level
    // keeps `level_chosen`, so the level is saved.
    let mut picker = open_over(catalogue());
    picker.move_chip(-1);
    picker.move_chip(1);
    let choice = picker.choice(false).expect("a choice");
    assert!(choice.level_chosen);
    assert_eq!(choice.level.as_deref(), Some("high"));
    assert_eq!(saves(&choice).len(), 2);
}

#[test]
fn a_model_without_levels_saves_model_only() {
    assert_eq!(
        saves(&choice("zeta/z1", None, false)),
        [("model".to_owned(), "zeta/z1".to_owned())]
    );
    assert_eq!(
        saves(&choice("zeta/z1", None, true)),
        [("model".to_owned(), "zeta/z1".to_owned())]
    );
}

#[test]
fn save_model_false_saves_only_the_level() {
    let choice = Choice {
        save_model: false,
        ..choice("acme/m1", Some("high"), true)
    };
    assert_eq!(
        saves(&choice),
        [("models.\"acme/m1\".thinking".to_owned(), "high".to_owned())]
    );
}

#[test]
fn session_only_saves_nothing() {
    let choice = Choice {
        session_only: true,
        ..choice("acme/m1", Some("high"), true)
    };
    assert!(saves(&choice).is_empty());
}

#[test]
fn command_args_carry_thinking_exactly_when_there_is_a_level() {
    assert_eq!(
        command_args(&choice("acme/m1", Some("high"), false)),
        ModelArgs {
            model: "acme/m1".to_owned(),
            thinking: Some("high".to_owned()),
        }
    );
    assert_eq!(
        command_args(&choice("zeta/z1", None, false)),
        ModelArgs {
            model: "zeta/z1".to_owned(),
            thinking: None,
        }
    );
}

#[test]
fn start_args_carry_the_model_exactly_with_a_level_override() {
    // No `:level` suffix: the session tries the exact string first, and
    // the per-run override outranks every file.
    assert_eq!(
        start_args(&choice("acme/m1", Some("high"), true)),
        (
            "acme/m1".to_owned(),
            Some("models.\"acme/m1\".thinking=high".to_owned())
        )
    );
    assert_eq!(
        start_args(&choice("zeta/z1", None, false)),
        ("zeta/z1".to_owned(), None)
    );
}

#[test]
fn a_logged_out_focus_is_not_a_model_choice() {
    let mut picker = open_over(Vec::new());
    picker.catalogue.logged_out = vec![LoggedOutProvider {
        provider: "acme".to_owned(),
        login: true,
        hint: String::new(),
    }];
    picker.move_row(1);
    assert_eq!(
        picker.focus(),
        Some(super::install::Stop::LoggedOut("acme".to_owned()))
    );
    assert!(picker.choice(false).is_none());
    assert!(picker.choice(true).is_none());
}

#[test]
fn choice_is_none_while_closed_or_with_no_scoped_row() {
    let closed = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    assert!(closed.choice(false).is_none());
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        scoped: vec!["gone/x".to_owned()],
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    assert!(picker.choice(false).is_none());
}

#[test]
fn clicks_choose_at_the_row_and_chip() {
    let mut models = catalogue();
    models[0].roles = vec!["review".to_owned()];
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models,
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        scoped: vec!["acme/m1".to_owned(), "zeta/z3".to_owned()],
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    // Layout rows: 0 the filter, 1 the buttons, 2 the `acme` heading,
    // 3 `acme/m1` with its roles cell, 4 the `zeta` heading, 5 `zeta/z3`.
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // A heading chooses nothing.
    assert_eq!(picker.click_cell(2, 0), None);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // The filter and the buttons choose nothing either.
    assert_eq!(picker.click_cell(0, 0), None);
    assert_eq!(picker.click_cell(1, 0), None);
    // A name cell chooses its row at its chip: untouched, so only the
    // model is saved.
    let choice = picker.click_cell(5, 0).expect("a choice");
    assert_eq!(choice.reference, "zeta/z3");
    assert!(!choice.level_chosen);
    assert!(choice.save_model);
    assert!(!choice.session_only);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(4));
    // A roles cell selects its row without choosing.
    assert_eq!(picker.click_cell(3, 1), None);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    assert!(
        picker
            .open
            .as_ref()
            .is_some_and(|open| open.touched.iter().all(|touched| !touched))
    );
    // A chip chooses its row at that level: `acme/m1` declares `low`
    // then `high`, past its roles cell.
    let choice = picker.click_cell(3, 3).expect("a choice");
    assert_eq!(choice.reference, "acme/m1");
    assert_eq!(choice.level.as_deref(), Some("high"));
    assert!(choice.level_chosen);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.selected, 0);
    assert_eq!(open.chips.first().copied().flatten(), Some(1));
    assert!(open.touched.first().copied().unwrap_or(false));
    // The first cell past the last chip only selects the row.
    assert_eq!(picker.click_cell(3, 4), None);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // A row past the frame chooses nothing.
    assert_eq!(picker.click_cell(40, 0), None);
}

#[test]
fn scope_opens_over_every_model_whatever_the_scope() {
    let models = catalogue();
    for scoped in [Vec::new(), vec!["acme/m1".to_owned(), "gone/x".to_owned()]] {
        assert_eq!(
            shown_in(&models, &scoped, false, Mode::Scope, None, ""),
            [0, 1, 2, 3, 4]
        );
    }
}

#[test]
fn an_open_checklist_starts_marked_from_the_list() {
    let mut picker = ModelPicker {
        scoped: vec!["acme/m2".to_owned(), "gone/x".to_owned()],
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![false, true, false, false, false])
    );
    // Any other open keeps no marks.
    picker.open(Mode::Choose, None);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(Vec::new())
    );
}

#[test]
fn toggle_mark_flips_only_the_selected_row() {
    let mut picker = ModelPicker {
        scoped: vec!["acme/m1".to_owned()],
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    picker.move_row(1);
    picker.toggle_mark();
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, true, false, false, false])
    );
    picker.toggle_mark();
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    // With no marks kept, toggling changes nothing.
    picker.open(Mode::Choose, None);
    picker.toggle_mark();
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(Vec::new())
    );
}

#[test]
fn adopt_scoped_keeps_touched_rows_and_derives_the_rest() {
    let mut picker = ModelPicker {
        scoped: vec!["acme/m2".to_owned()],
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    assert_eq!(
        picker.open.as_ref().map(|open| open.toggled.clone()),
        Some(vec![false, false, false, false, false])
    );
    // The person toggles row 2 off: it stays off against the new
    // list, while row 1 adopts it and row 3 stays unmarked.
    picker.move_row(1);
    picker.toggle_mark();
    picker.adopt_scoped(vec![
        "acme/m1".to_owned(),
        "acme/m2".to_owned(),
        "gone/x".to_owned(),
    ]);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    // Toggling row 2 on keeps it marked against an answer
    // omitting it; toggling twice more ends marked the same way.
    picker.toggle_mark();
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, true, false, false, false])
    );
    picker.adopt_scoped(vec!["acme/m1".to_owned()]);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, true, false, false, false])
    );
    picker.toggle_mark();
    picker.toggle_mark();
    picker.adopt_scoped(vec!["acme/m1".to_owned()]);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, true, false, false, false])
    );
}

#[test]
fn scope_clicks_toggle_the_mark_cell_and_select_on_any_other() {
    let mut picker = ModelPicker {
        scoped: Vec::new(),
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    // Layout rows: 0 the filter, 1 the buttons, 2 the `acme` heading,
    // 3 `acme/m1`.
    assert_eq!(picker.click_cell(3, 0), None);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // The name cell selects without toggling.
    assert_eq!(picker.click_cell(4, 1), None);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    // A heading toggles nothing.
    assert_eq!(picker.click_cell(2, 0), None);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    // The checklist never chooses, on any cell.
    assert_eq!(picker.click_cell(3, 0), None);
    assert!(picker.choice(false).is_none());
    assert!(picker.choice(true).is_none());
}

#[test]
fn toggle_mark_with_no_shown_row_changes_nothing() {
    let mut picker = ModelPicker {
        scoped: vec!["acme/m1".to_owned()],
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    picker.push_query('q');
    picker.push_query('q');
    picker.push_query('q');
    assert_eq!(picker.query(), "qqq");
    picker.toggle_mark();
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    assert!(picker.is_open());
}

#[test]
fn marks_survive_query_edits() {
    let mut picker = ModelPicker {
        scoped: Vec::new(),
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    picker.toggle_mark();
    picker.push_query('z');
    // The selection moved onto the first shown row; toggling it marks
    // a second row while the first stays marked but hidden.
    picker.toggle_mark();
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, true, false, false])
    );
    picker.clear_query();
    assert_eq!(picker.query(), "");
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, true, false, false])
    );
}

#[test]
fn scoped_save_orders_marked_then_keeps_uninstalled_old_entries() {
    let models = catalogue();
    let old = vec![
        "gone/x".to_owned(),
        "zeta/z3".to_owned(),
        "acme/m2".to_owned(),
    ];
    // `zeta/z3` is installed but unmarked: it stays dropped, while the
    // uninstalled `gone/x` is kept in its old order.
    assert_eq!(
        scoped_save(&models, &[false, false, true, false, false], &old),
        vec!["zeta/z1".to_owned(), "gone/x".to_owned()]
    );
    // Marked references come in catalogue order whatever the old order.
    assert_eq!(
        scoped_save(&models, &[false, false, false, true, true], &old),
        vec![
            "zeta/z2".to_owned(),
            "zeta/z3".to_owned(),
            "gone/x".to_owned()
        ]
    );
}

#[test]
fn scoped_save_with_every_marked_keeps_the_old_order_behind() {
    let models = catalogue();
    assert_eq!(
        scoped_save(
            &models,
            &[true, true, true, true, true],
            &["gone/y".to_owned(), "gone/x".to_owned()]
        ),
        vec![
            "acme/m1".to_owned(),
            "acme/m2".to_owned(),
            "zeta/z1".to_owned(),
            "zeta/z2".to_owned(),
            "zeta/z3".to_owned(),
            "gone/y".to_owned(),
            "gone/x".to_owned()
        ]
    );
}

#[test]
fn scoped_save_with_none_marked_clears() {
    let models = catalogue();
    assert!(scoped_save(&models, &[false, false, false, false, false], &[]).is_empty());
    // Even an unavailable old entry is dropped: written as `[]`, an
    // empty list reads as every model.
    assert!(
        scoped_save(
            &models,
            &[false, false, false, false, false],
            &["gone/x".to_owned(), "acme/m1".to_owned()]
        )
        .is_empty()
    );
}

#[test]
fn a_read_keeps_checklist_marks_by_reference() {
    let mut picker = ModelPicker {
        scoped: vec!["acme/m1".to_owned(), "zeta/z9".to_owned()],
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    // Unmark the installed `acme/m1`.
    picker.toggle_mark();
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![false, false, false, false, false])
    );
    // The answer drops `acme/m2` and adds `zeta/z9`: the kept rows hold
    // their marks, and the new row starts marked from the saved list.
    let mut models = catalogue();
    models.remove(1);
    models.push(entry("zeta/z9", &["low"], Some("low"), None));
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models,
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![false, false, false, false, true])
    );
}

#[test]
fn a_read_leaves_a_choose_open_without_marks() {
    let mut picker = ModelPicker {
        scoped: vec!["acme/m1".to_owned()],
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Choose, None);
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(Vec::new())
    );
}

#[test]
fn a_read_through_an_empty_catalogue_marks_from_the_list_again() {
    let mut picker = ModelPicker {
        scoped: vec!["acme/m1".to_owned(), "gone/x".to_owned()],
        ..ModelPicker::default()
    };
    picker.catalogue = Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    };
    picker.open(Mode::Scope, None);
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    // A refresh that briefly empties the catalogue leaves no rows, so
    // no marks either.
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models: Vec::new(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(Vec::new())
    );
    // The next answer marks every row from the saved list again, so
    // toggling and saving work.
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models: catalogue(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    assert_eq!(
        picker.open.as_ref().map(|open| open.marks.clone()),
        Some(vec![true, false, false, false, false])
    );
    picker.move_row(1);
    picker.toggle_mark();
    let marks = picker.open.as_ref().expect("open").marks.clone();
    assert_eq!(marks, vec![true, true, false, false, false]);
    assert_eq!(
        scoped_save(&picker.catalogue.models, &marks, &picker.scoped),
        vec![
            "acme/m1".to_owned(),
            "acme/m2".to_owned(),
            "gone/x".to_owned()
        ]
    );
}

#[test]
fn typing_narrows_the_shown_rows_in_catalogue_order() {
    let models = catalogue();
    let rows = shown_in(&models, &[], false, Mode::Choose, None, "z1 z2");
    assert!(rows.is_empty());
    let rows = shown_in(&models, &[], false, Mode::Choose, None, "zeta");
    assert_eq!(rows, [2, 3, 4]);
    let rows = shown_in(&models, &[], false, Mode::Choose, None, "m1");
    assert_eq!(rows, [0]);
}

#[test]
fn typing_keeps_the_selection_on_a_shown_model() {
    let mut picker = open_over(catalogue());
    picker.move_row(1);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
    // `acme/m2` matches "m2": the selection stays on its model.
    picker.push_query('m');
    picker.push_query('2');
    assert_eq!(picker.query(), "m2");
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
}

#[test]
fn typing_moves_the_selection_to_the_first_shown_row() {
    let mut picker = open_over(catalogue());
    picker.move_row(1);
    // `acme/m2` hides under "z": the selection moves to `zeta/z1`.
    picker.push_query('z');
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(2));
}

#[test]
fn typing_with_no_match_keeps_the_hidden_selection() {
    let mut picker = open_over(catalogue());
    picker.push_query('q');
    picker.push_query('q');
    picker.push_query('q');
    let rows = shown_in(
        &picker.catalogue.models,
        &picker.scoped,
        false,
        Mode::Choose,
        None,
        picker.query(),
    );
    assert!(rows.is_empty());
    // With no row shown the selection stays where it was, hidden.
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    // Clearing the query shows every row again, on the same selection.
    picker.clear_query();
    assert_eq!(picker.query(), "");
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
}

#[test]
fn typing_keeps_chips_and_touched() {
    let mut picker = open_over(catalogue());
    picker.move_chip(-1);
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.chips.first().copied().flatten(), Some(0));
    assert!(open.touched.first().copied().unwrap_or(false));
    // A level chosen with the arrows survives typing.
    picker.push_query('m');
    picker.push_query('1');
    let open = picker.open.as_ref().unwrap();
    assert_eq!(open.chips.first().copied().flatten(), Some(0));
    assert!(open.touched.first().copied().unwrap_or(false));
}

#[test]
fn backspace_on_an_empty_query_changes_nothing() {
    let mut picker = open_over(catalogue());
    picker.pop_query();
    assert_eq!(picker.query(), "");
    assert!(picker.is_open());
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(0));
    picker.clear_query();
    assert_eq!(picker.query(), "");
    assert!(picker.is_open());
}

#[test]
fn backspace_drops_the_last_letter_and_widens_the_filter() {
    let mut picker = open_over(catalogue());
    picker.push_query('m');
    picker.push_query('2');
    let narrow = shown_in(
        &picker.catalogue.models,
        &picker.scoped,
        false,
        Mode::Choose,
        None,
        picker.query(),
    );
    assert_eq!(narrow, [1]);
    picker.pop_query();
    assert_eq!(picker.query(), "m");
    // `acme/m1` shows again; the selection stays on `acme/m2`.
    let wide = shown_in(
        &picker.catalogue.models,
        &picker.scoped,
        false,
        Mode::Choose,
        None,
        picker.query(),
    );
    assert_eq!(wide, [0, 1]);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
}

#[test]
fn with_no_row_shown_choice_is_none_and_chips_do_not_move() {
    let mut picker = open_over(catalogue());
    picker.push_query('q');
    picker.push_query('q');
    picker.push_query('q');
    assert_eq!(picker.choice(false), None);
    assert_eq!(picker.choice(true), None);
    let before = picker.open.as_ref().expect("open").chips.clone();
    picker.move_chip(-1);
    picker.move_chip(1);
    assert_eq!(picker.open.as_ref().expect("open").chips, before);
}

#[test]
fn the_scope_toggle_keeps_the_query_and_refilters() {
    let mut picker = open_over(catalogue());
    picker.scoped = vec!["acme/m1".to_owned(), "acme/m2".to_owned()];
    picker.push_query('z');
    assert_eq!(picker.query(), "z");
    // Under the scope nothing matches: showing all refilters the same
    // query onto every installed model.
    picker.toggle_show_all();
    assert_eq!(picker.query(), "z");
    let open = picker.open.as_ref().unwrap();
    assert!(open.show_all);
    assert_eq!(open.selected, 2);
    picker.toggle_show_all();
    assert_eq!(picker.query(), "z");
}

#[test]
fn a_replacement_with_a_query_keeps_the_selection_on_the_shown_rows() {
    let mut picker = open_over(catalogue());
    picker.move_row(1);
    picker.push_query('a');
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
    // The answer removes `acme/m2`: the old index clamps onto `zeta/z1`,
    // which matches "a" and shows, so it stays selected.
    let mut models = catalogue();
    models.remove(1);
    picker.store(Ok(Catalogue {
        installable: Vec::new(),
        models,
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    let open = picker.open.as_ref().unwrap();
    assert_eq!(picker.catalogue.models[open.selected].reference, "zeta/z1");
    assert_eq!(picker.query(), "a");
}

#[test]
fn thinking_drops_its_target_row_on_a_non_matching_query() {
    let models = catalogue();
    let target = Some(("acme/m1".to_owned(), None));
    let rows = shown_in(&models, &[], false, Mode::Thinking, target.as_ref(), "");
    assert!(rows.contains(&0));
    let rows = shown_in(&models, &[], false, Mode::Thinking, target.as_ref(), "zeta");
    assert!(!rows.contains(&0));
    assert_eq!(rows, [2, 3, 4]);
}

#[test]
fn the_checklist_filters_every_installed_model() {
    let models = catalogue();
    // The scope is ignored, and Space is part of the query.
    let scoped = vec!["acme/m1".to_owned()];
    assert_eq!(
        shown_in(&models, &scoped, false, Mode::Scope, None, "z"),
        [2, 3, 4]
    );
    assert_eq!(
        shown_in(&models, &scoped, false, Mode::Scope, None, "acme 2"),
        [1]
    );
    assert_eq!(
        shown_in(&models, &scoped, false, Mode::Scope, None, ""),
        [0, 1, 2, 3, 4]
    );
}

/// An open picker over `catalogue()` with `lists`, for the view tests.
fn open_listed(lists: Vec<crate::catalogue::ListAge>) -> ModelPicker {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists,
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    picker
}

#[test]
fn the_view_lists_every_provider_with_its_models() {
    let picker = open_over(catalogue());
    let view = view_of(&picker);
    assert_eq!(view.filter, "");
    assert_eq!(view.count, "5 models");
    assert_eq!(view.toggle, None);
    assert_eq!(view.buttons_at, 1);
    assert!(!view.no_match);
    assert!(view.status.is_empty());
    let providers: Vec<&str> = view
        .sections
        .iter()
        .map(|section| section.provider.as_str())
        .collect();
    assert_eq!(providers, ["acme", "zeta"]);
    // No list times read: every section is unknown.
    assert!(
        view.sections
            .iter()
            .all(|section| matches!(section.state, Fresh::Unknown))
    );
    let ids: Vec<&str> = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter().map(|model| model.id.as_str()))
        .collect();
    assert_eq!(ids, ["m1", "m2", "z1", "z2", "z3"]);
    // The selection opens on the first row, whose layout index is 3:
    // the filter is 0, the buttons 1, the heading 2.
    assert_eq!(view.focused, Some(3));
    assert_eq!(view.sections[0].models[0].at, 3);
}

#[test]
fn the_view_marks_chips_saved_levels_and_the_current_model() {
    let mut picker = open_over(catalogue());
    picker.open(Mode::Choose, Some(("acme/m2", Some("high"))));
    let laid = picker
        .view(&ctx(Some(84_000), 0, Some("acme/m2")))
        .expect("open");
    let m2 = &laid.sections[0].models[1];
    // `acme/m2` configures `high` (index 1) and the open preselects it.
    assert_eq!(m2.saved, Some(1));
    assert_eq!(m2.chip, Some(1));
    assert!(m2.current);
    // The current model shows "—", whatever its price.
    assert_eq!(m2.cost.as_deref(), Some("—"));
    assert_eq!(
        m2.price,
        price_text(picker.catalogue.models[1].price.as_ref(), Some(84_000))
    );
    // `acme/m1` configures nothing but declares `high` (index 1).
    let m1 = &laid.sections[0].models[0];
    assert_eq!(m1.saved, None);
    assert_eq!(m1.chip, Some(1));
    assert!(!m1.current);
    // No price names no rebuild money: the size alone.
    assert_eq!(m1.cost.as_deref(), Some("~84k tokens"));
    // With no prompt size the cost column stays out everywhere.
    let plain = view_of(&picker);
    assert!(
        plain
            .sections
            .iter()
            .flat_map(|section| section.models.iter())
            .all(|model| model.cost.is_none())
    );
}

#[test]
fn the_view_keeps_prices_on_the_current_model_and_without_usage() {
    let mut models = catalogue();
    models[1].price = Some(crate::catalogue::Price {
        micros_per_mtok: 3_750_000,
        input: 3_000_000,
        output: 15_000_000,
        tiers: vec![],
    });
    let mut picker = open_over(models);
    picker.open(Mode::Choose, Some(("acme/m2", Some("high"))));
    let current = picker.view(&ctx(Some(84_000), 0, Some("acme/m2"))).unwrap();
    assert_eq!(
        current.sections[0].models[1].price.as_deref(),
        Some("$3.00 in · $15.00 out /M")
    );
    let plain = view_of(&picker);
    for (row, entry) in plain
        .sections
        .iter()
        .flat_map(|section| &section.models)
        .zip(&picker.catalogue.models)
    {
        assert_eq!(row.price, price_text(entry.price.as_ref(), None));
    }
}

#[test]
fn the_view_counts_the_scope_and_marks_its_models_when_shown_all() {
    let mut picker = open_over(catalogue());
    picker.scoped = vec!["acme/m1".to_owned(), "zeta/z3".to_owned()];
    picker.open(Mode::Choose, None);
    let scoped = view_of(&picker);
    assert_eq!(scoped.count, "scoped · 2 of 5");
    assert_eq!(scoped.toggle.as_deref(), Some("[show all]"));
    assert!(
        scoped
            .sections
            .iter()
            .flat_map(|section| section.models.iter())
            .all(|model| !model.scoped)
    );
    picker.toggle_show_all();
    let all = view_of(&picker);
    assert_eq!(all.count, "5 models");
    assert_eq!(all.toggle.as_deref(), Some("[show scoped]"));
    let scoped_ids: Vec<&str> = all
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .filter(|model| model.scoped)
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(scoped_ids, ["m1", "z3"]);
}

#[test]
fn the_checklist_view_counts_marks_and_keeps_its_footer() {
    let mut picker = open_over(catalogue());
    picker.scoped = vec!["acme/m1".to_owned(), "zeta/z2".to_owned()];
    picker.open(Mode::Scope, None);
    // A session-only wait names a row: the checklist still draws no
    // session-only row.
    picker.session_only = Some((contract::SessionId("s_1".to_owned()), "acme/m1".to_owned()));
    // Unfiltered, two of five marked.
    let view = view_of(&picker);
    assert_eq!(view.count, " 2 of 5 marked ");
    assert_eq!(view.toggle, None);
    assert_eq!(view.buttons_at, 1);
    assert!(!view.refresh);
    assert!(!view.no_match);
    assert_eq!(
        view.footer,
        [
            ("↑↓", "move"),
            ("PgUp/PgDn", "page"),
            ("Enter", "toggle"),
            ("Type", "filter"),
            ("Backspace", "erase"),
            ("Ctrl+S", "save"),
            ("Ctrl+R", "refresh"),
            ("Esc", "close")
        ]
    );
    for model in view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
    {
        assert!(model.mark.is_some());
        assert_eq!(model.chip, None);
        assert!(!model.session_only);
    }
    let marks: Vec<bool> = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .map(|model| model.mark.unwrap_or(false))
        .collect();
    assert_eq!(marks, [true, false, false, true, false]);
    // Filtered to three shown rows, both marks held: m counts hidden
    // marks too.
    picker.push_query('z');
    let view = view_of(&picker);
    assert_eq!(view.count, " 3 of 5 models · 2 marked ");
    assert!(!view.no_match);
    // A query matching nothing shows no rows but keeps both marks.
    picker.push_query('q');
    picker.push_query('q');
    picker.push_query('q');
    let view = view_of(&picker);
    assert_eq!(view.count, " 0 of 5 models · 2 marked ");
    assert!(view.no_match);
    // A choosing open keeps the refresh button.
    picker.open(Mode::Choose, None);
    assert!(view_of(&picker).refresh);
}

#[test]
fn the_view_shows_stale_lists_refreshing() {
    let mut picker = open_listed(vec![
        crate::catalogue::ListAge {
            provider: "acme".to_owned(),
            updated_ms: Some(1_000),
            stale: true,
        },
        crate::catalogue::ListAge {
            provider: "zeta".to_owned(),
            updated_ms: Some(1_000),
            stale: false,
        },
    ]);
    picker.take_read();
    let view = picker.view(&ctx(None, 61_000, None)).expect("open");
    assert!(matches!(view.sections[0].state, Fresh::Refreshing));
    // A fresh list still shows its age: 60 seconds is "1m".
    assert!(matches!(view.sections[1].state, Fresh::Updated(ref age) if age == "1m"));
    // `Every` refreshes every list, whatever the cache holds.
    picker.refreshing = Some(crate::catalogue::Refresh::Every);
    let view = view_of(&picker);
    assert!(
        view.sections
            .iter()
            .all(|section| matches!(section.state, Fresh::Refreshing))
    );
}

#[test]
fn the_view_marks_the_session_only_choice() {
    use contract::SessionId;
    let mut picker = open_over(catalogue());
    let session = SessionId("s_1".to_owned());
    picker.session_only = Some((session, "zeta/z1".to_owned()));
    let view = view_of(&picker);
    let only: Vec<&str> = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .filter(|model| model.session_only)
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(only, ["z1"]);
}

#[test]
fn the_view_filters_ids_and_marks_the_hits() {
    let mut picker = open_over(catalogue());
    picker.push_query('m');
    picker.push_query('2');
    let view = view_of(&picker);
    assert_eq!(view.filter, "m2");
    assert_eq!(view.count, "1 of 5 models");
    assert!(!view.no_match);
    let ids: Vec<&str> = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter().map(|model| model.id.as_str()))
        .collect();
    assert_eq!(ids, ["m2"]);
    assert_eq!(view.sections[0].models[0].hits, [true, true]);
}

#[test]
fn the_view_with_no_match_holds_one_line_and_no_focus() {
    let mut picker = open_over(catalogue());
    picker.push_query('z');
    picker.push_query('z');
    picker.push_query('z');
    let view = view_of(&picker);
    assert!(view.no_match);
    assert!(view.sections.is_empty());
    assert_eq!(view.focused, None);
    assert_eq!(view.count, "0 of 5 models");
}

#[test]
fn the_empty_filter_line_needs_a_typed_query() {
    let mut picker = open_over(catalogue());
    // A scope hiding every installed model leaves no rows, but with
    // no query typed there is no empty-filter line.
    picker.scoped = vec!["gone/x".to_owned()];
    let layout = picker.layout().expect("the picker is open");
    assert!(!layout.contains(&RowAt::NoMatch), "{layout:?}");
    // A typed query matching nothing shows the one dim line.
    picker.push_query('z');
    picker.push_query('z');
    picker.push_query('z');
    let layout = picker.layout().expect("the picker is open");
    assert!(layout.contains(&RowAt::NoMatch), "{layout:?}");
}

#[test]
fn an_empty_catalogue_has_no_empty_filter_line() {
    let mut picker = open_over(Vec::new());
    picker.take_read();
    picker.store(Ok(Catalogue::default()));
    picker.push_query('q');
    // No installed model, so no empty-filter line: the status names
    // the empty catalogue instead.
    let layout = picker.layout().expect("the picker is open");
    assert_eq!(layout, vec![RowAt::Filter, RowAt::Buttons]);
    assert!(!layout.contains(&RowAt::NoMatch), "{layout:?}");
    assert_eq!(
        view_of(&picker).status,
        ["No models. Install a provider: fiber extension install <name>.".to_owned()]
    );
}

#[test]
fn rebuild_cost_rounds_sizes_and_picks_tiers() {
    // Under 1000 tokens the size stays whole; at 1000 it kilos.
    assert_eq!(rebuild_cost(999, None), "~999 tokens");
    assert_eq!(rebuild_cost(1000, None), "~1k tokens");
    // Half up: 1499 rounds down, 1500 rounds up.
    assert_eq!(rebuild_cost(1499, None), "~1k tokens");
    assert_eq!(rebuild_cost(1500, None), "~2k tokens");
    let price = crate::catalogue::Price {
        micros_per_mtok: 2_000_000,
        input: 2_000_000,
        output: 8_000_000,
        tiers: vec![crate::catalogue::PriceTier {
            input_tokens_above: 100_000,
            micros_per_mtok: 3_000_000,
            input: 3_000_000,
            output: 12_000_000,
        }],
    };
    // At and below the tier's edge the base price holds; above it the
    // tier's does. 80k tokens at $3.75 is $0.30.
    assert_eq!(
        rebuild_cost(
            80_000,
            Some(&crate::catalogue::Price {
                micros_per_mtok: 3_750_000,
                input: 3_000_000,
                output: 15_000_000,
                tiers: Vec::new(),
            })
        ),
        "~80k tokens · $0.30"
    );
    assert!(rebuild_cost(99_999, Some(&price)).ends_with("· $0.20"));
    assert!(rebuild_cost(100_000, Some(&price)).ends_with("· $0.20"));
    assert!(rebuild_cost(100_001, Some(&price)).ends_with("· $0.30"));
}

/// One left-out group for `provider`'s unset `setting`, over `ids`
/// with their display names.
fn left_out(
    provider: &str,
    extension: &str,
    file: &str,
    setting: &str,
    login: bool,
    ids: &[(&str, Option<&str>)],
) -> LeftOutGroup {
    LeftOutGroup {
        provider: provider.to_owned(),
        extension: extension.to_owned(),
        file: file.to_owned(),
        setting: setting.to_owned(),
        login,
        models: ids
            .iter()
            .map(|(id, name)| LeftOutModel {
                id: (*id).to_owned(),
                name: name.map(str::to_owned),
            })
            .collect(),
    }
}

/// An open choosing picker over `models` with `groups`.
fn open_left_out(models: Vec<ModelEntry>, groups: Vec<LeftOutGroup>) -> ModelPicker {
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models,
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: groups,
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    picker
}

/// The count rows of every shown section, in order.
fn count_rows(view: &PickerView) -> Vec<&str> {
    view.sections
        .iter()
        .flat_map(|section| section.left_out.iter())
        .map(|row| row.text.as_str())
        .collect()
}

#[test]
fn left_out_matching_is_per_field_not_a_substring() {
    // Each word is an in-order subsequence of one field: provider, id
    // or display name. Only a word with a `/` spans two fields.
    assert!(matches_left_out("acme", "m1", Some("Opus Five"), ""));
    assert!(matches_left_out(
        "acme",
        "m1",
        Some("Opus Five"),
        "acme opus"
    ));
    assert!(matches_left_out("acme", "m1", Some("Opus Five"), "OPUS"));
    assert!(matches_left_out("acme", "m1", None, "acme m1"));
    // A display name is the only field carrying "zed".
    assert!(matches_left_out("acme", "m1", Some("Zed Two"), "zed"));
    assert!(!matches_left_out("acme", "m1", None, "zed"));
    // "em1" is a subsequence of "acmem1", but no one field holds it
    // in order: per-field matching hides the row.
    assert!(!matches_left_out("acme", "m1", None, "em1"));
    assert!(!matches_left_out("acme", "m1", Some("Opus Five"), "em1"));
    assert!(matches_left_out("acme", "m1", None, "acme/m1"));
}

#[test]
fn a_login_group_counts_without_any_environment_clause() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", Some("Acme One")), ("m2", None)],
        )],
    );
    let view = view_of(&picker);
    assert_eq!(
        count_rows(&view),
        ["2 models need workspace: run `fiber login acme`"]
    );
    let text = count_rows(&view)[0];
    assert!(!text.contains("export"), "{text}");
    assert!(!text.contains("ACME"), "{text}");
    assert!(!text.contains("hub's environment"), "{text}");
}

#[test]
fn a_credential_label_group_names_the_supplied_file() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "api_key",
            false,
            &[("m1", Some("Acme One"))],
        )],
    );
    let view = view_of(&picker);
    assert_eq!(
        count_rows(&view),
        ["1 model needs api_key: set it in `config/acme-ext.json`"]
    );
}

#[test]
fn a_first_party_group_names_the_short_file() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "opencode",
            "github.com/aakshintala/fiber/providers/opencode",
            "config/opencode.json",
            "workspace",
            true,
            &[("m1", None)],
        )],
    );
    let view = view_of(&picker);
    assert_eq!(
        count_rows(&view),
        ["1 model needs workspace: run `fiber login opencode`"]
    );
    let text = count_rows(&view)[0];
    assert!(text.contains("config/opencode.json") || text.contains("fiber login opencode"));
    // The row never derives a path from the full extension name.
    assert!(!text.contains("github.com"), "{text}");
}

#[test]
fn the_count_row_counts_only_the_models_the_query_keeps() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", Some("Acme One")), ("m2", None)],
        )],
    );
    picker.push_query('m');
    picker.push_query('1');
    let view = view_of(&picker);
    assert_eq!(
        count_rows(&view),
        ["1 model needs workspace: run `fiber login acme`"]
    );
}

#[test]
fn a_display_name_only_query_keeps_its_count_row() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", Some("Zed Two"))],
        )],
    );
    // Neither the provider nor the id carries "zed": only the display
    // name does.
    for c in "zed".chars() {
        picker.push_query(c);
    }
    assert_eq!(
        count_rows(&view_of(&picker)),
        ["1 model needs workspace: run `fiber login acme`"]
    );
    // A query no field carries hides the row.
    for c in "qqq".chars() {
        picker.push_query(c);
    }
    let view = view_of(&picker);
    assert!(count_rows(&view).is_empty(), "{:?}", count_rows(&view));
    assert!(view.sections.is_empty());
}

#[test]
fn a_query_matching_nothing_shows_no_match_over_an_all_left_out_catalogue() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", None)],
        )],
    );
    for c in "zzz".chars() {
        picker.push_query(c);
    }
    let view = view_of(&picker);
    assert!(view.no_match);
    assert!(view.sections.is_empty());
    let layout = picker.layout().expect("the picker is open");
    assert!(layout.contains(&RowAt::NoMatch), "{layout:?}");
}

#[test]
fn an_all_left_out_catalogue_reads_zero_models_without_an_install_prompt() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", Some("Acme One")), ("m2", None)],
        )],
    );
    // The read answered: the status below is the catalogue's own.
    let catalogue = picker.catalogue.clone();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.store(Ok(catalogue));
    let view = view_of(&picker);
    assert_eq!(view.count, "0 models");
    assert!(view.status.is_empty(), "{:?}", view.status);
    assert_eq!(view.sections.len(), 1);
    assert_eq!(view.sections[0].provider, "acme");
    assert!(view.sections[0].models.is_empty());
    assert_eq!(
        count_rows(&view),
        ["2 models need workspace: run `fiber login acme`"]
    );
    // A typed query matching nothing still shows the empty-filter line
    // instead of the install prompt.
    for c in "zzz".chars() {
        picker.push_query(c);
    }
    let view = view_of(&picker);
    assert!(view.no_match);
    assert!(view.status.is_empty(), "{:?}", view.status);
}

#[test]
fn count_rows_show_in_the_choosing_picker_only() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let groups = || {
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", None)],
        )]
    };
    let mut picker = open_left_out(Vec::new(), groups());
    picker.open(Mode::Thinking, Some(("acme/m1", None)));
    assert!(count_rows(&view_of(&picker)).is_empty());
    // The normal prompt stays with the group still held: no count row
    // can show here.
    let catalogue = picker.catalogue.clone();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.store(Ok(catalogue));
    assert_eq!(
        view_of(&picker).status,
        ["No models. Install a provider: fiber extension install <name>.".to_owned()]
    );
    let mut picker = open_left_out(Vec::new(), groups());
    picker.open(Mode::Scope, None);
    assert!(count_rows(&view_of(&picker)).is_empty());
    let catalogue = picker.catalogue.clone();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.store(Ok(catalogue));
    assert_eq!(
        view_of(&picker).status,
        ["No models. Install a provider: fiber extension install <name>.".to_owned()]
    );
}

#[test]
fn count_rows_follow_the_scope_unless_show_all() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut picker = open_left_out(
        vec![
            entry("acme/m1", &[], None, None),
            entry("zeta/z1", &[], None, None),
        ],
        vec![
            left_out(
                "acme",
                "acme-ext",
                "config/acme-ext.json",
                "workspace",
                true,
                &[("m9", None)],
            ),
            left_out(
                "beta",
                "beta-ext",
                "config/beta-ext.json",
                "workspace",
                true,
                &[("b1", None)],
            ),
        ],
    );
    picker.scoped = vec!["acme/m1".to_owned(), "zeta/z1".to_owned()];
    picker.open(Mode::Choose, None);
    // `beta` has no installed in-scope model: no section, no count row.
    let view = view_of(&picker);
    let providers: Vec<&str> = view
        .sections
        .iter()
        .map(|section| section.provider.as_str())
        .collect();
    assert_eq!(providers, ["acme", "zeta"]);
    assert_eq!(
        count_rows(&view),
        ["1 model needs workspace: run `fiber login acme`"]
    );
    // A query matching only the left-out model keeps the section: the
    // scope gate does not read the query.
    for c in "m9".chars() {
        picker.push_query(c);
    }
    let view = view_of(&picker);
    let providers: Vec<&str> = view
        .sections
        .iter()
        .map(|section| section.provider.as_str())
        .collect();
    assert_eq!(providers, ["acme"]);
    assert_eq!(
        count_rows(&view),
        ["1 model needs workspace: run `fiber login acme`"]
    );
    assert_eq!(view.count, "0 of 2 models");
    // "Show all" shows the all-left-out provider too.
    picker.clear_query();
    picker.toggle_show_all();
    let view = view_of(&picker);
    let providers: Vec<&str> = view
        .sections
        .iter()
        .map(|section| section.provider.as_str())
        .collect();
    assert_eq!(providers, ["acme", "beta", "zeta"]);
    assert_eq!(
        count_rows(&view),
        [
            "1 model needs workspace: run `fiber login acme`",
            "1 model needs workspace: run `fiber login beta`",
        ]
    );
}

#[test]
fn count_row_headings_stay_in_provider_order() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let picker = open_left_out(
        vec![
            entry("a/m1", &[], None, None),
            entry("c/m1", &[], None, None),
        ],
        vec![left_out(
            "b",
            "b-ext",
            "config/b-ext.json",
            "workspace",
            true,
            &[("b1", None), ("b2", None)],
        )],
    );
    let view = view_of(&picker);
    let providers: Vec<&str> = view
        .sections
        .iter()
        .map(|section| section.provider.as_str())
        .collect();
    assert_eq!(providers, ["a", "b", "c"]);
    assert!(view.sections[0].left_out.is_empty());
    assert_eq!(
        view.sections[1]
            .left_out
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["2 models need workspace: run `fiber login b`"]
    );
    assert!(view.sections[2].left_out.is_empty());
    assert_eq!(view.count, "2 models");
}

#[test]
fn count_rows_are_never_focused_or_chosen() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut picker = open_left_out(
        vec![
            entry("acme/m1", &[], None, None),
            entry("acme/m2", &[], None, None),
        ],
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m9", None)],
        )],
    );
    // Layout rows: 0 the filter, 1 the buttons, 2 the heading, 3 the
    // count row, 4 and 5 the models.
    let layout = picker.layout().expect("the picker is open");
    assert_eq!(
        layout,
        vec![
            RowAt::Filter,
            RowAt::Buttons,
            RowAt::Heading("acme".to_owned()),
            RowAt::LeftOut {
                provider: "acme".to_owned(),
                setting: "workspace".to_owned(),
            },
            RowAt::Model(0),
            RowAt::Model(1),
        ]
    );
    // Walking down past the last model clamps instead of stopping on
    // the count row.
    picker.move_row(1);
    picker.move_row(1);
    picker.move_row(1);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
    assert_eq!(picker.focus(), Some(super::install::Stop::Model(1)));
    // The count row carries its layout index, for the frame's scroll
    // accounting.
    let view = view_of(&picker);
    assert_eq!(
        view.sections[0]
            .left_out
            .iter()
            .map(|row| row.at)
            .collect::<Vec<_>>(),
        [3]
    );
    // A frame row or click on the count row changes nothing.
    picker.select_frame_row(3);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
    assert_eq!(picker.click_cell(3, 0), None);
    assert_eq!(picker.open.as_ref().map(|open| open.selected), Some(1));
    assert!(picker.choice(false).is_some());
}

#[test]
fn left_out_statuses_keep_read_error_loading_and_refresh() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    // A read error wins over the group.
    let mut picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", None)],
        )],
    );
    picker.store(Err("the lists could not be read".to_owned()));
    assert_eq!(
        view_of(&picker).status,
        ["the lists could not be read".to_owned()]
    );
    // A read in flight still reads as loading.
    let picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "acme",
            "acme-ext",
            "config/acme-ext.json",
            "workspace",
            true,
            &[("m1", None)],
        )],
    );
    assert_eq!(
        view_of(&picker).status,
        ["Reading the model lists…".to_owned()]
    );
    // A running refresh beside listed models reads as refreshing.
    let mut picker = open_left_out(
        vec![entry("acme/m1", &[], None, None)],
        vec![left_out(
            "zeta",
            "zeta-ext",
            "config/zeta-ext.json",
            "workspace",
            true,
            &[("z9", None)],
        )],
    );
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    assert_eq!(view_of(&picker).status, ["refreshing…".to_owned()]);
    // The refresh beside an all-left-out provider still counts it.
    let view = view_of(&picker);
    assert_eq!(
        count_rows(&view),
        ["1 model needs workspace: run `fiber login zeta`"]
    );
}

#[test]
fn left_out_control_characters_show_as_spaces() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let picker = open_left_out(
        Vec::new(),
        vec![left_out(
            "ac\tme",
            "acme-ext",
            "config/acme-ext.json",
            "work\tspace",
            false,
            &[("m1", None)],
        )],
    );
    let view = view_of(&picker);
    let rows = count_rows(&view);
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].chars().any(|c| c == '\t'), "{}", rows[0]);
    assert_eq!(
        rows[0],
        "1 model needs work space: set it in `config/acme-ext.json`"
    );
    // Filtering still reads the original values.
    assert!(matches_left_out("ac\tme", "m1", None, "acme"));
    assert!(matches_left_out("ac\tme", "m1", None, "c\tm"));
}

#[test]
fn a_tier_in_force_shortens_the_switch_size() {
    let price = crate::catalogue::Price {
        micros_per_mtok: 2_000_000,
        input: 2_000_000,
        output: 8_000_000,
        tiers: vec![crate::catalogue::PriceTier {
            input_tokens_above: 100_000,
            micros_per_mtok: 3_000_000,
            input: 3_000_000,
            output: 12_000_000,
        }],
    };
    assert_eq!(rebuild_cost(99_999, Some(&price)), "~100k tokens · $0.20");
    assert_eq!(rebuild_cost(100_000, Some(&price)), "~100k tokens · $0.20");
    assert_eq!(rebuild_cost(100_001, Some(&price)), "~100k · $0.30");
}

#[test]
fn price_text_reads_rates_free_none_and_the_tier() {
    use crate::catalogue::{Price, PriceTier};
    assert_eq!(price_text(None, Some(84_000)), None);
    let mut price = Price {
        micros_per_mtok: 0,
        input: 0,
        output: 0,
        tiers: vec![],
    };
    for usage in [None, Some(84_000)] {
        assert_eq!(price_text(Some(&price), usage).as_deref(), Some("free"));
    }
    price.output = 1_000_000;
    assert_eq!(
        price_text(Some(&price), None).as_deref(),
        Some("$0.00 in · $1.00 out /M")
    );
    price.input = 1_000_000;
    price.output = 0;
    assert_eq!(
        price_text(Some(&price), None).as_deref(),
        Some("$1.00 in · $0.00 out /M")
    );
    price.input = 2_000_000;
    price.output = 8_000_000;
    price.tiers.push(PriceTier {
        input_tokens_above: 100_000,
        micros_per_mtok: 3_000_000,
        input: 3_000_000,
        output: 12_000_000,
    });
    for usage in [None, Some(99_999), Some(100_000)] {
        assert_eq!(
            price_text(Some(&price), usage).as_deref(),
            Some("$2.00 in · $8.00 out /M")
        );
    }
    assert_eq!(
        price_text(Some(&price), Some(100_001)).as_deref(),
        Some("$3.00 in · $12.00 out /M · tier 100k+")
    );
    price.input = 4_000;
    price.output = 15_000_000;
    assert_eq!(
        price_text(Some(&price), None).as_deref(),
        Some("$0.00 in · $15.00 out /M")
    );
    price.tiers[0].input = 0;
    price.tiers[0].output = 0;
    assert_eq!(
        price_text(Some(&price), Some(100_001)).as_deref(),
        Some("free")
    );
    price.tiers[0].input = 1;
    assert_eq!(
        price_text(Some(&price), Some(100_001)).as_deref(),
        Some("$0.00 in · $0.00 out /M · tier 100k+")
    );
    price.tiers[0].input = 0;
    price.tiers[0].output = 1;
    assert_eq!(
        price_text(Some(&price), Some(100_001)).as_deref(),
        Some("$0.00 in · $0.00 out /M · tier 100k+")
    );
    price.tiers[0].input = 3_000_000;
    price.tiers[0].output = 12_000_000;
    for (threshold, mark) in [
        (500, "500+"),
        (999, "999+"),
        (1000, "1k+"),
        (1001, "1k+"),
        (128_500, "128k+"),
    ] {
        price.tiers[0].input_tokens_above = threshold;
        assert_eq!(
            price_text(Some(&price), Some(threshold + 1)),
            Some(format!("$3.00 in · $12.00 out /M · tier {mark}"))
        );
    }
}

#[test]
fn age_says_seconds_minutes_hours_then_days() {
    assert_eq!(age(0), "0s");
    assert_eq!(age(999), "0s");
    assert_eq!(age(59_000), "59s");
    assert_eq!(age(60_000), "1m");
    assert_eq!(age(59 * 60_000), "59m");
    assert_eq!(age(60 * 60_000), "1h");
    assert_eq!(age(23 * 60 * 60_000), "23h");
    assert_eq!(age(24 * 60 * 60_000), "1d");
    assert_eq!(age(9 * 24 * 60 * 60_000), "9d");
}

#[test]
fn the_home_choice_marks_only_its_row() {
    let picker = open_over(catalogue());
    // With no home choice no row draws the third row.
    let view = view_of(&picker);
    assert!(
        view.sections
            .iter()
            .flat_map(|section| section.models.iter())
            .all(|model| !model.session_only)
    );
    // The home choice marks its model, wherever the attached mark is.
    let home = PickerCtx {
        usage: None,
        wall_ms: 0,
        spinner: "⠋",
        current: None,
        home_only: Some("acme/m2"),
    };
    let view = picker.view(&home).expect("open");
    let only: Vec<&str> = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .filter(|model| model.session_only)
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(only, ["m2"]);
}

#[test]
fn an_answer_with_nothing_owed_leaves_no_mark_and_keeps_balance() {
    // Owed 0: an answer with no read out clears no mark, and the next
    // take/store cycle still balances.
    let mut picker = open_over(catalogue());
    picker.store(Err("gone".to_owned()));
    assert_eq!(picker.refreshing, None);
    assert_eq!(picker.owed, 0);
    picker.refresh();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Every));
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, Some(crate::catalogue::Refresh::Every));
    picker.store(Err("gone".to_owned()));
    assert_eq!(picker.refreshing, None);
    assert_eq!(picker.owed, 0);
    // A taken `Cached` read counts as owed too, without ever marking.
    picker.want = Some(crate::catalogue::Refresh::Cached);
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Cached));
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, None);
    picker.store(Err("gone".to_owned()));
    assert_eq!(picker.owed, 0);
    assert_eq!(picker.refreshing, None);
}

#[test]
fn one_owed_read_clears_the_mark_when_it_answers() {
    // Owed 1: one read out, and its answer clears the mark.
    let mut picker = open_over(catalogue());
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, Some(crate::catalogue::Refresh::Stale));
    picker.store(Err("gone".to_owned()));
    assert_eq!(picker.owed, 0);
    assert_eq!(picker.refreshing, None);
}

#[test]
fn a_second_owed_read_keeps_the_mark_until_it_answers() {
    // Owed 2: a refresh queued behind a running read. The older answer
    // counts down without clearing, so the queued read keeps its mark
    // until its own answer lands.
    let mut picker = open_over(catalogue());
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.refresh();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Every));
    assert_eq!(picker.owed, 2);
    picker.store(Err("the first read's group died".to_owned()));
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, Some(crate::catalogue::Refresh::Every));
    picker.store(Err("the second read's group died".to_owned()));
    assert_eq!(picker.owed, 0);
    assert_eq!(picker.refreshing, None);
}

#[test]
fn the_startup_read_counts_as_owed_until_it_answers() {
    // The startup ask bypasses `take_read`, so it counts through
    // `note_asked`: its answer landing after a meanwhile taken read keeps
    // that read's mark.
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: Vec::new(),
            models: catalogue(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.note_asked();
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, None);
    picker.open(Mode::Choose, None);
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    assert_eq!(picker.owed, 2);
    // The startup read answers first, while the open read still runs.
    picker.store(Err("gone".to_owned()));
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, Some(crate::catalogue::Refresh::Stale));
    picker.store(Err("gone".to_owned()));
    assert_eq!(picker.owed, 0);
    assert_eq!(picker.refreshing, None);
}

#[test]
fn takes_merged_into_the_queued_slot_answer_once() {
    // Two Ctrl+R presses while a `Stale` read runs merge into the one
    // queued slot and answer once: the third take counts nothing more,
    // so two answers clear the mark instead of leaking one owed read.
    let mut picker = open_over(catalogue());
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.refresh();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Every));
    assert_eq!(picker.owed, 2);
    picker.refresh();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Every));
    assert_eq!(picker.owed, 2);
    picker.store(Err("the running read died".to_owned()));
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, Some(crate::catalogue::Refresh::Every));
    picker.store(Err("the queued read died".to_owned()));
    assert_eq!(picker.owed, 0);
    assert_eq!(picker.refreshing, None);
}

#[test]
fn a_failed_queued_start_answers_its_single_owed_read() {
    // The queued start's spawn failure sends one error for the whole
    // queue (`catalogue::Reader::ask_with`): it answers the one counted
    // queued read, clearing the mark instead of leaking it.
    let mut picker = open_over(catalogue());
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Stale));
    picker.refresh();
    assert_eq!(picker.take_read(), Some(crate::catalogue::Refresh::Every));
    assert_eq!(picker.owed, 2);
    // The running read answers, then the queued start fails to spawn.
    picker.store(Err("the running read died".to_owned()));
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, Some(crate::catalogue::Refresh::Every));
    picker.store(Err(
        "terminal: could not start the model-list reader: no thread".to_owned(),
    ));
    assert_eq!(picker.owed, 0);
    assert_eq!(picker.refreshing, None);
}

#[test]
fn a_failed_spawn_followed_by_two_asks_keeps_the_mark_until_the_last_answer() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use crate::Input;
    use crate::catalogue::{ReadModels, Reader, Refresh};
    // #2738's P1: a failed spawn's error waits unconsumed while two
    // later takes ask. Both wait on the busy reader (one queued, one
    // merged) instead of starting over the error, so two answers arrive
    // for two owed reads and the mark holds until the last one.
    let read: ReadModels = Arc::new(|_| Ok(Catalogue::default()));
    let mut reader = Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();
    let spawns = Arc::new(Mutex::new(0usize));
    let counting = || {
        let spawns = Arc::clone(&spawns);
        move |_: std::thread::Builder,
              _: Box<dyn FnOnce() + Send + 'static>|
              -> std::io::Result<std::thread::JoinHandle<()>> {
            *spawns.lock().unwrap() += 1;
            Err(std::io::Error::other("no thread"))
        }
    };
    let mut picker = open_over(catalogue());
    assert_eq!(picker.take_read(), Some(Refresh::Stale));
    reader.ask_with(Refresh::Stale, &tx, counting());
    // Two Ctrl+R presses before the failure's error is consumed.
    picker.refresh();
    assert_eq!(picker.take_read(), Some(Refresh::Every));
    reader.ask_with(Refresh::Every, &tx, counting());
    picker.refresh();
    assert_eq!(picker.take_read(), Some(Refresh::Every));
    reader.ask_with(Refresh::Every, &tx, counting());
    assert_eq!(picker.owed, 2);
    assert_eq!(picker.refreshing, Some(Refresh::Every));
    // Only the failed start spawned: the next ask queued, the third
    // merged into it. Without the fix the second ask spawns again, and
    // the two counted answers clear the mark before the third lands.
    assert_eq!(*spawns.lock().unwrap(), 1);
    // The failure's error answers first, keeping the queued read's mark.
    let wait = fakes::Deadline::after(Duration::from_secs(10));
    let first = match wait.recv(&rx) {
        Ok(Input::Models(result)) => result,
        Ok(_) => panic!("the failed spawn: the failure, not anything else"),
        Err(error) => panic!("waited 10s for the failure: {error}"),
    };
    match &first {
        Err(message) => assert_eq!(
            message,
            "terminal: could not start the model-list reader: no thread"
        ),
        Ok(_) => panic!("the failed spawn: the failure, not an answer"),
    }
    picker.store(first);
    reader.done(&tx);
    assert_eq!(picker.owed, 1);
    assert_eq!(picker.refreshing, Some(Refresh::Every));
    // The queued read runs now and answers last, clearing the mark.
    let queued = fakes::Deadline::after(Duration::from_secs(10));
    let second = match queued.recv(&rx) {
        Ok(Input::Models(result)) => result,
        Ok(_) => panic!("the queued read: an answer, not anything else"),
        Err(error) => panic!("waited 10s for the queued read: {error}"),
    };
    assert!(second.is_ok());
    picker.store(second);
    reader.done(&tx);
    assert_eq!(picker.owed, 0);
    assert_eq!(picker.refreshing, None);
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn move_row_zero_with_no_focus_moves_nothing() {
    // No model shows but a not-installed row lists: nothing is
    // focused, so a zero step moves nothing onto the rows.
    let mut picker = ModelPicker {
        catalogue: Catalogue {
            installable: vec!["openai".to_owned()],
            models: Vec::new(),
            notices: Vec::new(),
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        },
        ..ModelPicker::default()
    };
    picker.open(Mode::Choose, None);
    assert!(picker.focus().is_none());
    picker.move_row(0);
    assert!(picker.focus().is_none());
}

#[test]
fn a_known_row_comes_before_a_new_row_of_the_same_bare_id() {
    let new = |reference: &str| ModelEntry {
        is_new: true,
        ..entry(reference, &[], None, None)
    };
    let picker = open_over(vec![
        new("openai/gpt-5.4-mini-2026-03-17"),
        new("openai/other-2026-03-17"),
        entry("openai/gpt-5.4-mini", &[], None, None),
    ]);
    let view = view_of(&picker);
    let ids: Vec<&str> = view
        .sections
        .iter()
        .flat_map(|section| &section.models)
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "other-2026-03-17",
            "gpt-5.4-mini",
            "gpt-5.4-mini-2026-03-17"
        ]
    );
}
