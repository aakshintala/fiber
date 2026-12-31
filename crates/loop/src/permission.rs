//! Steps 1 to 6 of the permission order (`docs/permissions.md`, "The order a
//! call is judged in"): the pure judgment over one call, and the pure check
//! of a person's answer. No I/O and no log writes; `calls.rs` reads the rules
//! once per call, writes the decision lines and waits for a reply.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract::commands::{RememberScope, ReplyAnswer};
use contract::events::{DecidedBy, Decision, Grant, RuleOffer, RuleScope, StandingRule};
use contract::rules::{RuleDecision, RulesError, StandingRules};
use contract::shapes::{DeclaredEffects, Effect};
use contract::tool::Effects;

/// What a session's calls are judged against (`docs/permissions.md`, "The
/// order a call is judged in").
pub struct Permissions {
    /// The workspace, as `session_started` records it; fast paths resolve
    /// against it.
    pub workspace: String,
    /// Fiber home's `credentials/` directory.
    pub credentials: PathBuf,
    /// The path of every configured `file` credential source, absolute
    /// (`docs/permissions.md`, "Credentials").
    pub credential_files: Vec<PathBuf>,
    /// The standing rules.
    pub rules: Arc<dyn contract::rules::Rules>,
}

/// What steps 1 to 6 say about one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Refused. `reason` is `tool_call_completed`'s reason; `why` is
    /// `permission_resolved`'s reason and the model's text.
    Deny {
        by: DecidedBy,
        reason: &'static str,
        why: String,
    },
    /// A standing ask matched: ask a person, naming the rule that asked.
    Ask(StandingRule),
    /// A person must approve this call.
    PersonApproval,
    /// Allowed. `None` is a fast path, which writes no `permission_resolved`;
    /// `Some` says what the decision line reports.
    Allow(Option<DecidedBy>),
    /// Steps 1 to 6 said nothing: the reviewer decides (#294).
    Review,
}

/// Judges one call of `tool` with `effects`: the credential deny, a standing
/// deny, a standing ask, a fast path, a session grant, then a standing
/// allow. `rules` is both files read now; `grants` are the session's grants
/// so far. `home` is Fiber home, resolved inside the fast-path check;
/// `credentials` is the resolved credentials directory and `files` the
/// resolved configured credential files.
#[allow(
    clippy::too_many_arguments,
    reason = "each is one input to the judgment; none belong together"
)]
#[cfg(test)]
pub(crate) fn judge(
    tool: &str,
    effects: &Effects,
    rules: &Result<StandingRules, RulesError>,
    grants: &[Grant],
    known: &crate::known_hosts::KnownHosts,
    workspace: &Path,
    added: &[PathBuf],
    home: &Path,
    credentials: &Path,
    files: &[PathBuf],
) -> Verdict {
    judge_with_person_approval(
        tool,
        effects,
        false,
        rules,
        grants,
        known,
        workspace,
        added,
        home,
        credentials,
        files,
    )
}

/// Judges a call as [`judge`] does, with an additional mandatory person
/// approval declared by its tool. Denies still take precedence; the approval
/// outranks standing asks, fast paths, grants, allows and reviewer fallback.
#[allow(
    clippy::too_many_arguments,
    reason = "the call inputs and direct person-approval declaration are one judgment"
)]
pub(crate) fn judge_with_person_approval(
    tool: &str,
    effects: &Effects,
    person_approval: bool,
    rules: &Result<StandingRules, RulesError>,
    grants: &[Grant],
    known: &crate::known_hosts::KnownHosts,
    workspace: &Path,
    added: &[PathBuf],
    home: &Path,
    credentials: &Path,
    files: &[PathBuf],
) -> Verdict {
    let rules = match deny_steps(tool, effects, rules, workspace, credentials, files) {
        Ok(rules) => rules,
        Err(denied) => return denied,
    };
    if person_approval {
        return Verdict::PersonApproval;
    }
    let subject = effects.subject.as_deref();
    if let Some(rule) = find(rules, tool, subject, RuleDecision::Ask) {
        return Verdict::Ask(rule);
    }
    if effects.always_reviewed {
        return Verdict::Review;
    }
    // The confined fast path: a call Fiber runs only inside the sandbox
    // needs no reviewer (`docs/permissions.md`, "The destructive-command
    // guard"). A guarded call skips every fast path, not just this one:
    // the guard over-matches by design, so a guarded `reads` must still
    // meet grants, allows and the reviewer. Only an unconfined call reaches
    // the existing fast paths, so the guard removes nothing there.
    if effects.declared.confined {
        if !effects.review_when_confined {
            return Verdict::Allow(None);
        }
    } else if fast_path(&effects.declared, workspace, added, home) || known_network(effects, known)
    {
        return Verdict::Allow(None);
    }
    if grants
        .iter()
        .any(|grant| grant.tool == tool && matches(&grant.prefix, subject))
    {
        return Verdict::Allow(Some(DecidedBy::SessionGrant));
    }
    if find(rules, tool, subject, RuleDecision::Allow).is_some() {
        return Verdict::Allow(Some(DecidedBy::StandingRule));
    }
    Verdict::Review
}

/// Replaces the step-7 reviewer fallback with an audited allow when the
/// session disabled reviewer permission. Earlier verdicts stay unchanged.
pub(crate) fn without_reviewer(verdict: Verdict) -> Verdict {
    if matches!(&verdict, Verdict::Review) {
        Verdict::Allow(Some(DecidedBy::ReviewerDisabled))
    } else {
        verdict
    }
}

/// Network-only calls with a complete, known host list need no reviewer.
fn known_network(effects: &Effects, known: &crate::known_hosts::KnownHosts) -> bool {
    !effects.declared.effects.is_empty()
        && effects
            .declared
            .effects
            .iter()
            .all(|effect| *effect == Effect::Network)
        && effects
            .hosts
            .as_ref()
            .is_some_and(|hosts| known.all_known(hosts))
}

/// Inner admission is the anchor; only the denies apply to an inner call.
pub(crate) fn inner_verdict(
    tool: &str,
    effects: &Effects,
    rules: &Result<StandingRules, RulesError>,
    workspace: &Path,
    credentials: &Path,
    files: &[PathBuf],
) -> Verdict {
    match deny_steps(tool, effects, rules, workspace, credentials, files) {
        Ok(_) => Verdict::Allow(None),
        Err(denied) => denied,
    }
}

/// Steps 1 and 2, shared by both call paths; unreadable rules fail closed.
fn deny_steps<'a>(
    tool: &str,
    effects: &Effects,
    rules: &'a Result<StandingRules, RulesError>,
    workspace: &Path,
    credentials: &Path,
    files: &[PathBuf],
) -> Result<&'a StandingRules, Verdict> {
    if let Some(why) = credential_why(
        &effects.declared,
        &effects.deny_paths,
        workspace,
        credentials,
        files,
    ) {
        return Err(Verdict::Deny {
            by: DecidedBy::CredentialDeny,
            reason: "credentials",
            why,
        });
    }
    let rules = match rules {
        Ok(rules) => rules,
        Err(error) => {
            return Err(Verdict::Deny {
                by: DecidedBy::StandingRule,
                reason: "rules_unreadable",
                why: error.0.clone(),
            });
        }
    };
    let subject = effects.subject.as_deref();
    if find(rules, tool, subject, RuleDecision::Deny).is_some() {
        return Err(Verdict::Deny {
            by: DecidedBy::StandingRule,
            reason: "standing_rule",
            why: "A standing rule refuses this call.".to_owned(),
        });
    }
    Ok(rules)
}

/// Why the credential deny refuses a call with `declared` effects, if it
/// does: one of its paths, or of `deny_paths`, touches the credentials directory or one of
/// `files`, by being it, sitting inside it, or containing it (Fiber home,
/// `$HOME`, `/`), since a recursive read of a containing directory reads
/// every stored key. Containment is by whole path components. A path that
/// does not resolve counts as touching (fail closed). With no paths in
/// either list it never matches. `credentials` and `files` are resolved. A
/// refusal for containing the credentials directory names that path as
/// declared, unless its spelling passes through the directory.
pub(crate) fn credential_why(
    declared: &DeclaredEffects,
    deny_paths: &[String],
    workspace: &Path,
    credentials: &Path,
    files: &[PathBuf],
) -> Option<String> {
    // `join` replaces the workspace when the path is absolute.
    let resolved: Vec<(&str, Option<PathBuf>)> = declared
        .paths
        .iter()
        .flatten()
        .chain(deny_paths)
        .map(|path| (path.as_str(), super::calls::resolve(&workspace.join(path))))
        .collect();
    let within = |path: &Option<PathBuf>, protected: &Path| {
        path.as_ref().is_none_or(|path| path.starts_with(protected))
    };
    let containing = |protected: &Path| {
        resolved
            .iter()
            .find(|(_, path)| path.as_ref().is_some_and(|p| protected.starts_with(p)))
            .map(|(declared, _)| *declared)
    };
    let touches = |protected: &Path| {
        resolved.iter().any(|(_, path)| within(path, protected)) || containing(protected).is_some()
    };
    // A path at or inside the directory outranks one that contains it: a
    // narrower folder would not get that call through.
    if resolved.iter().any(|(_, path)| within(path, credentials)) {
        return Some("The call touches Fiber's credential directory.".to_owned());
    }
    if let Some(path) = containing(credentials) {
        // A spelling such as `credentials/token/..` would print what it
        // passes through.
        let passes_through = workspace
            .join(path)
            .ancestors()
            .any(|prefix| within(&super::calls::resolve(prefix), credentials));
        let named = if passes_through {
            "A declared path".to_owned()
        } else {
            format!("`{path}`")
        };
        return Some(format!(
            "{named} contains Fiber's credential directory, so the call is refused. \
             Name a narrower folder."
        ));
    }
    files
        .iter()
        .any(|file| touches(file))
        .then(|| "The call touches a configured credential file.".to_owned())
}

/// `path` with symlinks resolved and `..` removed, or as given when it does
/// not resolve: how the loop holds what the credential deny protects.
pub(crate) fn resolved(path: PathBuf) -> PathBuf {
    super::calls::resolve(&path).unwrap_or(path)
}

/// Whether a call with `declared` effects takes a fast path
/// (`docs/permissions.md`, "Fast paths"): it only reads, or it writes only
/// inside the workspace or an added folder and outside the `.git/` and
/// `.fiber/` directories below the root it sits under, or it writes only
/// Markdown files inside extension data directories in Fiber `home`.
pub(crate) fn fast_path(
    declared: &DeclaredEffects,
    workspace: &Path,
    added: &[PathBuf],
    home: &Path,
) -> bool {
    let only = |allowed: &[Effect]| declared.effects.iter().all(|e| allowed.contains(e));
    if only(&[Effect::Reads]) {
        return true;
    }
    only(&[Effect::Reads, Effect::Writes])
        && declared.paths.as_ref().is_some_and(|paths| {
            !paths.is_empty()
                && (paths
                    .iter()
                    .all(|p| inside(&workspace.join(p), workspace, added))
                    || paths.iter().all(|p| in_data(&workspace.join(p), home)))
        })
}

/// Whether `path`, symlinks resolved, sits in the workspace or an added
/// folder and under no `.git` or `.fiber` directory below the root it
/// sits under. Every root but the workspace is resolved, as the loop
/// holds them; the workspace resolves with the path. A root that is
/// itself a metadata directory, or sits below one, grants nothing: the
/// command rejects such a root, and this keeps the judgment closed if
/// one ever arrives another way.
fn inside(path: &Path, workspace: &Path, added: &[PathBuf]) -> bool {
    let Some(resolved) = super::calls::resolve(path) else {
        return false;
    };
    if under_root(&resolved, workspace) {
        return true;
    }
    added
        .iter()
        .filter(|root| !is_metadata(root))
        .any(|root| under_root(&resolved, root))
}

/// Whether `path` is itself a `.git` or `.fiber` directory or sits below
/// one: such a folder never joins the boundary (`docs/permissions.md`,
/// "Fast paths").
pub(crate) fn is_metadata(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str() == ".git" || c.as_os_str() == ".fiber")
}

/// Whether `resolved` sits under `root` with no `.git` or `.fiber`
/// directory on the way down.
fn under_root(resolved: &Path, root: &Path) -> bool {
    resolved.strip_prefix(root).is_ok_and(|rest| {
        !rest
            .components()
            .any(|c| c.as_os_str() == ".git" || c.as_os_str() == ".fiber")
    })
}

/// Whether `path`, symlinks resolved, is a Markdown file strictly inside an
/// extension data directory in Fiber `home` (`docs/permissions.md`, "Fast
/// paths"): below `data/<name>/`, or below `projects/<key>/data/<name>/`.
/// A path that resolves out through a link, or to no Markdown file, does
/// not qualify.
fn in_data(path: &Path, home: &Path) -> bool {
    let (Some(resolved), Some(home)) = (super::calls::resolve(path), super::calls::resolve(home))
    else {
        return false;
    };
    let Ok(rest) = resolved.strip_prefix(&home) else {
        return false;
    };
    let names: Vec<&std::ffi::OsStr> = rest.components().map(|c| c.as_os_str()).collect();
    let at = |index: usize, name: &str| names.get(index).is_some_and(|part| *part == name);
    let machine = names.len() >= 3 && at(0, "data");
    let project = names.len() >= 5 && at(0, "projects") && at(2, "data");
    (machine || project) && resolved.extension().is_some_and(|ext| ext == "md")
}

/// The matching rule with `decision` for `tool`, the project's where both
/// files match. A deny or an ask included: a call no rule can safely match
/// matches nothing.
fn find(
    rules: &StandingRules,
    tool: &str,
    subject: Option<&str>,
    decision: RuleDecision,
) -> Option<StandingRule> {
    for (scope, list) in [
        (RuleScope::Project, &rules.project),
        (RuleScope::Global, &rules.global),
    ] {
        if let Some(rule) = list.iter().find(|rule| {
            rule.decision == decision && rule.tool == tool && matches(&rule.prefix, subject)
        }) {
            return Some(StandingRule {
                scope,
                prefix: rule.prefix.clone(),
            });
        }
    }
    None
}

/// Whether `prefix` matches `subject` (`docs/permissions.md`, "What a rule
/// matches"): a prefix ending in `/` matches every subject that starts with
/// it; any other prefix matches a subject equal to it, and one that goes on
/// with a space. A call with no subject matches nothing.
pub(crate) fn matches(prefix: &str, subject: Option<&str>) -> bool {
    let Some(subject) = subject else {
        return false;
    };
    if prefix.ends_with('/') {
        return subject.starts_with(prefix);
    }
    subject == prefix
        || subject
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(' '))
}

/// What a person's answer carries.
pub(crate) struct Answer {
    /// Allow or deny.
    pub decision: Decision,
    /// With a denial, what the person typed.
    pub feedback: Option<String>,
    /// With an allow, what is remembered and where.
    pub remember: Option<Remembered>,
}

/// What an allow remembers.
pub(crate) struct Remembered {
    /// A session grant, or a standing rule in the project's rules file.
    pub scope: RememberScope,
    /// The request's `rule.subject` or `rule.prefix`.
    pub prefix: String,
}

impl Remembered {
    /// The grant an allow of `tool`'s call remembers: the session grant its
    /// line carries, and the standing rule its line names.
    pub(crate) fn grant(&self, tool: &str) -> Grant {
        Grant {
            tool: tool.into(),
            prefix: self.prefix.clone(),
        }
    }
}

/// Checks `reply` against `offer`, the request's rule offer (`None` on a
/// standing ask, which offers nothing to remember). `None`: the reply does
/// not fit and is dropped.
pub(crate) fn answer(offer: Option<&RuleOffer>, reply: &ReplyAnswer) -> Option<Answer> {
    let ReplyAnswer::Approval {
        decision,
        feedback,
        remember,
    } = reply
    else {
        return None;
    };
    match decision {
        Decision::Deny => {
            if remember.is_some() {
                return None;
            }
            Some(Answer {
                decision: *decision,
                feedback: feedback.clone(),
                remember: None,
            })
        }
        Decision::Allow => {
            if feedback.is_some() {
                return None;
            }
            let remember = match (remember, offer) {
                (None, _) => None,
                (Some(remembered), Some(offer))
                    if remembered.prefix == offer.subject || remembered.prefix == offer.prefix =>
                {
                    Some(Remembered {
                        scope: remembered.scope,
                        prefix: remembered.prefix.clone(),
                    })
                }
                _ => return None,
            };
            Some(Answer {
                decision: *decision,
                feedback: None,
                remember,
            })
        }
    }
}

#[cfg(test)]
#[path = "permission_tests.rs"]
mod tests;
