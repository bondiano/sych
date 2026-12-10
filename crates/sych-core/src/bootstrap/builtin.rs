//! The built-in checks a statement of the docs can map to, and the `.sych/config.yaml` switch
//! that turns each on.

use crate::architecture::{Check, rule_id};
use crate::config::ReviewProfile;
use crate::db_schema::{ALL_RULES, review_rule_id};
use crate::generic::pack;
use crate::scan::{HIDDEN_TEXT, SECRET, SUPPLY_CHAIN};

/// What turns a built-in check on in `.sych/config.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Profile(ReviewProfile),
    Architecture,
    SchemaLint,
}

fn architecture(check: Check) -> &'static str {
    match check {
        Check::ModuleCycle => "sibling modules that use each other in a circle",
        Check::Tangle => "things that know each other in a circle across modules",
        Check::FieldLeak => "code outside a type that works on a field the type keeps to itself",
        Check::ShallowModule => "a module that shows more working functions than it hides",
        Check::WideDirectory => "a directory with too many files of code",
        Check::LongFile => "a file of too many lines",
    }
}

/// Every built-in rule id with one line on what it checks and its switch.
pub(super) fn catalog() -> Vec<(String, String, Toggle)> {
    let security = Toggle::Profile(ReviewProfile::Security);
    let mut all = vec![
        (
            SECRET.to_owned(),
            "a committed private key, token or secret file".to_owned(),
            security,
        ),
        (
            HIDDEN_TEXT.to_owned(),
            "bidi overrides or invisible characters in added text".to_owned(),
            security,
        ),
        (
            SUPPLY_CHAIN.to_owned(),
            "a dependency from outside the package registry, or an install script".to_owned(),
            security,
        ),
    ];
    all.extend(Check::ALL.into_iter().map(|c| {
        let line = architecture(c).to_owned();
        (rule_id(c), line, Toggle::Architecture)
    }));
    all.extend(ALL_RULES.iter().map(|r| {
        let line = r.why.split(". ").next().unwrap_or(r.why).to_owned();
        (review_rule_id(r.id), line, Toggle::SchemaLint)
    }));
    all.extend(
        pack()
            .into_iter()
            .map(|g| (g.rule.id, g.rule.title, Toggle::Profile(g.profile))),
    );
    all
}

/// The switch of built-in rule `id`; `None` for an id that is not one.
pub fn toggle(id: &str) -> Option<Toggle> {
    (catalog().into_iter())
        .find(|(known, _, _)| known == id)
        .map(|(_, _, t)| t)
}
