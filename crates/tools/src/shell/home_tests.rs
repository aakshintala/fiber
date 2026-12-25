use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;

use contract::JobId;
use contract::keeper::{CommandHost, HostError, HostEvent, Spawn, Started};
use contract::shapes::Effect;
use contract::tool::{Effects, Tool};
use serde_json::{Map, json};

use super::{Home, deny_paths};
use crate::shell::Shell;

fn home(home: Option<&str>, fiber_home: Option<&str>) -> Home {
    Home::new(home.map(OsString::from), fiber_home.map(OsString::from))
}

fn resolve(command: &str, values: &Home) -> Vec<String> {
    deny_paths(command, Path::new("/work"), Path::new("/work"), &[], values)
}

fn both() -> Home {
    home(Some("/u"), Some("/f"))
}

#[test]
fn every_spelling_resolves_to_its_path() {
    for (spelling, expected) in [
        ("~/x", "/u/x"),
        ("$HOME/x", "/u/x"),
        ("\"$HOME/x\"", "/u/x"),
        ("\"$HOME\"/x", "/u/x"),
        ("${HOME}/x", "/u/x"),
        ("\"${HOME}/x\"", "/u/x"),
        ("$FIBER_HOME/x", "/f/x"),
        ("\"$FIBER_HOME/x\"", "/f/x"),
        ("${FIBER_HOME}/x", "/f/x"),
        ("\"${FIBER_HOME}/x\"", "/f/x"),
        ("$HOME", "/u"),
        ("\"$HOME\"", "/u"),
        ("${HOME}", "/u"),
        ("~", "/u"),
        ("$HOME/\"a b\"", "/u/a b"),
        ("~/\"a b\"", "/u/a b"),
        ("\"$HOME/$\"", ""),
    ] {
        let expected: Vec<String> = if expected.is_empty() {
            Vec::new()
        } else {
            vec![expected.to_owned()]
        };
        assert_eq!(
            resolve(&format!("cat {spelling}"), &both()),
            expected,
            "{spelling}"
        );
    }
}

#[test]
fn redirects_and_cd_resolve() {
    assert_eq!(resolve("cat < ~/x", &both()), ["/work", "/u/x"]);
    assert_eq!(
        resolve("cat <\"$FIBER_HOME/x\"", &both()),
        ["/work", "/f/x"]
    );
    assert_eq!(resolve("cd ~ && ls project", &both()), ["/u", "/u/project"]);
}

#[test]
fn a_quoted_tilde_is_not_expanded() {
    for command in ["cat '~/x'", "cat \"~/x\""] {
        let paths = resolve(command, &both());
        assert_eq!(paths, ["/work/~/x"], "{command}");
    }
}

#[test]
fn what_is_not_a_listed_spelling_gives_nothing() {
    for command in [
        "cat ~user/x",
        "cat ~\"/x\"",
        "cat a~/x",
        "cat --file=~/x",
        "cat x$HOME",
        "cat \"x$HOME\"",
        "cat $OTHER/x",
        "cat $HOMEX/x",
        "cat \"$HOMEX/x\"",
        "cat ${HOME:-x}/x",
        "cat \"${HOME:-x}/x\"",
        "cat $HOME$HOME",
        "cat $(echo ~)",
        "python -c 'open(1)' ~/x",
        "cat ~/x; npm test",
        "$HOME/bin/ls",
        "HOME=/tmp/x cat $HOME/.aws/credentials",
        "HOME=/tmp/x; cat $HOME/.aws/credentials",
        "export HOME=/tmp/x && cat $HOME/.aws/credentials",
        "FIBER_HOME=/tmp/x cat $FIBER_HOME/credentials/k",
        "unset HOME && cat ~/x",
    ] {
        assert!(resolve(command, &both()).is_empty(), "{command}");
    }
}

#[test]
fn an_unset_value_gives_nothing() {
    let values = home(None, None);
    for command in ["cat ~/x", "cat $HOME/x", "cat \"${FIBER_HOME}/x\""] {
        assert!(resolve(command, &values).is_empty(), "{command}");
    }
}

#[test]
fn an_empty_value_resolves_as_the_shell_expands_it() {
    let values = home(Some(""), Some(""));
    for spelling in [
        "~/tmp/k",
        "$HOME/tmp/k",
        "\"$HOME/tmp/k\"",
        "${HOME}/tmp/k",
        "$FIBER_HOME/tmp/k",
        "\"${FIBER_HOME}/tmp/k\"",
    ] {
        assert_eq!(
            resolve(&format!("cat {spelling}"), &values),
            ["/tmp/k"],
            "{spelling}"
        );
    }
}

#[test]
fn an_unquoted_expansion_to_nothing_is_no_word() {
    let values = home(Some(""), Some(""));
    for command in [
        "cat $HOME /tmp/k",
        "cat ${FIBER_HOME} /tmp/k",
        "cat >/dev/null $HOME /tmp/k",
    ] {
        assert_eq!(resolve(command, &values), ["/tmp/k"], "{command}");
    }
    // With the word gone the next one is the pattern, so the search reads
    // the working directory.
    assert_eq!(resolve("rg $HOME /tmp/k", &values), ["/work"]);
    // Quoted, or from `~`, the word stays, empty.
    for command in ["rg \"$HOME\" /tmp/k", "rg ~ /tmp/k"] {
        assert_eq!(resolve(command, &values), ["/tmp/k"], "{command}");
    }
}

#[test]
fn a_value_the_shell_would_split_or_glob_resolves_only_quoted() {
    for value in ["/a b", "/a*", "/a?", "/a["] {
        let values = home(Some(value), None);
        assert!(resolve("cat $HOME/x", &values).is_empty(), "{value}");
        assert!(resolve("cat ${HOME}", &values).is_empty(), "{value}");
        assert_eq!(
            resolve("cat \"$HOME/x\"", &values),
            [format!("{value}/x")],
            "{value}"
        );
    }
}

struct AddingHost;

impl CommandHost for AddingHost {
    fn start(&self, spec: Spawn, _: SyncSender<HostEvent>) -> Result<Started, HostError> {
        Err(HostError {
            id: spec.id,
            io: "not started".to_owned(),
        })
    }
    fn added_env(&self) -> Vec<(String, OsString)> {
        vec![("FIBER_HOME".to_owned(), OsString::from("/keeper"))]
    }
    fn stop(&self, _: &str) -> bool {
        true
    }
    fn write(&self, _: &str, _: &str) -> Result<(), HostError> {
        Ok(())
    }
    fn adopt(
        &self,
        _: &str,
        _: &JobId,
        _: &Path,
        _: Option<&Path>,
        _: bool,
    ) -> Result<(), HostError> {
        Ok(())
    }
}

fn shell(env: &[(&str, &str)]) -> Shell {
    Shell::new(std::env::temp_dir(), Arc::new(fakes::clock::SystemClock)).with_session_env(
        env.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    )
}

fn effects(shell: &Shell, arguments: serde_json::Value) -> Effects {
    let serde_json::Value::Object(arguments) = arguments else {
        return shell.effects(&Map::new()).unwrap();
    };
    shell.effects(&arguments).unwrap()
}

#[test]
fn a_home_spelling_stays_executes_with_no_declared_paths() {
    let shell = shell(&[("HOME", "/first"), ("HOME", "/u"), ("FIBER_HOME", "/f")]);
    for command in ["cat ~/notes", "cat \"$HOME/notes\""] {
        let effects = effects(&shell, json!({ "command": command }));
        assert_eq!(effects.declared.effects, [Effect::Executes], "{command}");
        assert!(!effects.declared.reversible, "{command}");
        assert_eq!(effects.declared.paths, None, "{command}");
        assert_eq!(effects.deny_paths, ["/u/notes"], "{command}");
    }
}

#[test]
fn a_full_path_read_has_no_deny_paths() {
    let effects = effects(&shell(&[("HOME", "/u")]), json!({"command": "cat /u/x"}));

    assert_eq!(effects.declared.effects, [Effect::Reads]);
    assert!(effects.deny_paths.is_empty());
}

#[test]
fn a_hosted_call_takes_the_fiber_home_the_host_adds() {
    let hosted = shell(&[]).with_host(Arc::new(AddingHost));
    let command = json!({"command": "cat $FIBER_HOME/x"});

    assert_eq!(effects(&hosted, command).deny_paths, ["/keeper/x"]);

    // The client's own pair wins over the host's.
    let over = shell(&[("FIBER_HOME", "/client")]).with_host(Arc::new(AddingHost));
    let command = json!({"command": "cat $FIBER_HOME/x"});

    assert_eq!(effects(&over, command).deny_paths, ["/client/x"]);
}
