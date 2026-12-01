//! Language-specific static effect extraction allowlists and pattern matchers.

use crate::config::EffectKind;
use crate::effects::{RegistryBinding, language_str};
use crate::{Language, glob_match};

pub(super) const EFFECT_LEDGER_INCOMPLETE: &str = "EFFECT_LEDGER_INCOMPLETE";

#[derive(Clone, Copy)]
pub(super) enum EffectMode<'a> {
    RequireTransaction {
        effects: &'a [String],
        kinds: &'a [EffectKind],
    },
    ForbidDetached {
        effects: &'a [String],
        kinds: &'a [EffectKind],
    },
    RequireCompanion {
        trigger_effects: &'a [String],
        required_effects: &'a [String],
    },
}

const fn effect_kind_str(kind: EffectKind) -> &'static str {
    match kind {
        EffectKind::DbWrite => "db_write",
        EffectKind::Event => "event",
        EffectKind::Network => "network",
        EffectKind::Cache => "cache",
        EffectKind::Filesystem => "filesystem",
        EffectKind::Subscription => "subscription",
        EffectKind::Ui => "ui",
        EffectKind::Other => "other",
    }
}

pub(super) fn matches_patterns(
    kind: EffectKind,
    target: &str,
    registry_id: Option<&str>,
    patterns: &[String],
) -> bool {
    let kind_str = effect_kind_str(kind);
    let kind_target = format!("{kind_str}:{target}");
    patterns.iter().any(|p| {
        registry_id.is_some_and(|id| glob_match(p, id))
            || glob_match(p, target)
            || glob_match(p, &kind_target)
            || p == kind_str
    })
}

pub(super) fn matches_companion_patterns(
    kind: EffectKind,
    target: &str,
    registry_id: Option<&str>,
    is_tx_boundary: bool,
    patterns: &[String],
) -> bool {
    if !is_tx_boundary {
        return matches_patterns(kind, target, registry_id, patterns);
    }

    let kind_str = effect_kind_str(kind);
    let kind_target = format!("{kind_str}:{target}");
    patterns.iter().any(|p| {
        (p.starts_with("tx:") && glob_match(p, target))
            || (p.starts_with("db_write:tx:") && glob_match(p, &kind_target))
    })
}

pub(super) fn matches_selector(
    kind: EffectKind,
    target: &str,
    registry_id: Option<&str>,
    effects: &[String],
    kinds: &[EffectKind],
) -> bool {
    kinds.contains(&kind) || matches_patterns(kind, target, registry_id, effects)
}

const TS_EXTRACTED_SHAPES: &[(EffectKind, &str)] = &[
    (EffectKind::Network, "useMutation"),
    (EffectKind::Network, "mutate"),
    (EffectKind::Network, "mutateAsync"),
    (EffectKind::Cache, "invalidateQueries"),
    (EffectKind::Cache, "invalidate"),
    (EffectKind::Cache, "refetch"),
    (EffectKind::Cache, "revalidate"),
    (EffectKind::Cache, "refetchQueries"),
    (EffectKind::Cache, "setQueryData"),
    (EffectKind::Subscription, "useEffect"),
    (EffectKind::Subscription, "useLayoutEffect"),
    (EffectKind::Subscription, "useInsertionEffect"),
    (EffectKind::Ui, "state set from an async result"),
];

const GO_EXTRACTED_SHAPES: &[(EffectKind, &str)] = &[
    (EffectKind::DbWrite, "Exec"),
    (EffectKind::DbWrite, "ExecContext"),
    (EffectKind::DbWrite, "Query"),
    (EffectKind::DbWrite, "QueryContext"),
    (EffectKind::DbWrite, "QueryRow"),
    (EffectKind::DbWrite, "QueryRowContext"),
    (EffectKind::DbWrite, "Prepare"),
    (EffectKind::DbWrite, "PrepareContext"),
    (EffectKind::DbWrite, "NamedExec"),
    (EffectKind::DbWrite, "NamedExecContext"),
    (EffectKind::DbWrite, "MustExec"),
    (EffectKind::DbWrite, "tx:Begin"),
    (EffectKind::DbWrite, "tx:BeginTx"),
    (EffectKind::DbWrite, "tx:Beginx"),
    (EffectKind::DbWrite, "tx:BeginTxx"),
    (EffectKind::DbWrite, "tx:Commit"),
    (EffectKind::DbWrite, "tx:Rollback"),
    (EffectKind::Filesystem, "os.WriteFile"),
    (EffectKind::Filesystem, "os.Create"),
    (EffectKind::Filesystem, "os.OpenFile"),
    (EffectKind::Filesystem, "os.Remove"),
    (EffectKind::Filesystem, "os.RemoveAll"),
    (EffectKind::Filesystem, "os.Rename"),
    (EffectKind::Filesystem, "os.Mkdir"),
    (EffectKind::Filesystem, "os.MkdirAll"),
    (EffectKind::Network, "http.Get"),
    (EffectKind::Network, "http.Post"),
    (EffectKind::Network, "http.PostForm"),
    (EffectKind::Network, "http.Head"),
    (EffectKind::Network, "http.NewRequest"),
    (EffectKind::Network, "http.NewRequestWithContext"),
    (EffectKind::Network, "Do"),
    (EffectKind::Network, "Get"),
    (EffectKind::Network, "Post"),
    (EffectKind::Network, "PostForm"),
    (EffectKind::Network, "Head"),
    (EffectKind::Network, "NewRequest"),
    (EffectKind::Network, "NewRequestWithContext"),
];

const PY_EXTRACTED_SHAPES: &[(EffectKind, &str)] = &[
    (EffectKind::DbWrite, "execute"),
    (EffectKind::DbWrite, "executemany"),
    (EffectKind::DbWrite, "executescript"),
    (EffectKind::DbWrite, "bulk_create"),
    (EffectKind::DbWrite, "bulk_update"),
    (EffectKind::DbWrite, "save"),
    (EffectKind::DbWrite, "add"),
    (EffectKind::DbWrite, "delete"),
    (EffectKind::DbWrite, "merge"),
    (EffectKind::DbWrite, "flush"),
    (EffectKind::DbWrite, "tx:commit"),
    (EffectKind::DbWrite, "tx:rollback"),
    (EffectKind::DbWrite, "tx:begin"),
    (EffectKind::DbWrite, "tx:atomic"),
    (EffectKind::DbWrite, "tx:begin_nested"),
    (EffectKind::Filesystem, "open"),
    (EffectKind::Filesystem, "write"),
    (EffectKind::Filesystem, "writelines"),
    (EffectKind::Filesystem, "write_text"),
    (EffectKind::Filesystem, "write_bytes"),
    (EffectKind::Filesystem, "unlink"),
    (EffectKind::Filesystem, "rmtree"),
    (EffectKind::Filesystem, "remove"),
    (EffectKind::Filesystem, "rename"),
    (EffectKind::Filesystem, "replace"),
    (EffectKind::Filesystem, "makedirs"),
    (EffectKind::Filesystem, "mkdir"),
    (EffectKind::Network, "get"),
    (EffectKind::Network, "post"),
    (EffectKind::Network, "put"),
    (EffectKind::Network, "patch"),
    (EffectKind::Network, "delete"),
    (EffectKind::Network, "request"),
    (EffectKind::Network, "urlopen"),
    (EffectKind::Network, "head"),
];

const fn is_kind_extracted(lang: Language, kind: EffectKind) -> bool {
    matches!(
        (lang, kind),
        (
            Language::Go | Language::Python,
            EffectKind::DbWrite | EffectKind::Filesystem | EffectKind::Network
        )
    )
}

pub(super) fn is_pattern_extracted(
    lang: Language,
    pattern: &str,
    registry: &[RegistryBinding],
) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() || lang == Language::Rust {
        return false;
    }

    if matches!(lang, Language::Go | Language::Python)
        && matches!(
            pat,
            "db_write"
                | "db_write:*"
                | "tx:*"
                | "db_write:tx:*"
                | "filesystem"
                | "filesystem:*"
                | "network"
                | "network:*"
        )
    {
        return true;
    }

    if pat.contains(['*', '?', '[']) {
        return false;
    }

    let shapes = match lang {
        Language::Rust => &[][..],
        Language::Go => GO_EXTRACTED_SHAPES,
        Language::Typescript => TS_EXTRACTED_SHAPES,
        Language::Python => PY_EXTRACTED_SHAPES,
    };
    if shapes.iter().any(|&(kind, target)| {
        pat == target || pat == format!("{}:{target}", effect_kind_str(kind))
    }) {
        return true;
    }

    let lang_name = language_str(lang);
    registry
        .iter()
        .filter(|b| b.language.as_deref() == Some(lang_name))
        .any(|b| {
            pat == b.registry_id
                || pat == b.symbol
                || pat == format!("{}:{}", effect_kind_str(b.kind), b.symbol)
        })
}

pub(super) fn language_effect_gap(
    path_str: &str,
    lang: Language,
    mode: EffectMode<'_>,
    registry: &[RegistryBinding],
) -> Option<(String, String)> {
    match (lang, mode) {
        (Language::Rust, _) => Some((
            EFFECT_LEDGER_INCOMPLETE.into(),
            format!("{path_str}: Rust has no effect ledger extractor"),
        )),
        (Language::Typescript, EffectMode::RequireTransaction { .. }) => Some((
            EFFECT_LEDGER_INCOMPLETE.into(),
            format!("{path_str}: TypeScript/JavaScript has no transaction-scope effect extractor"),
        )),
        (Language::Typescript, EffectMode::ForbidDetached { .. }) => Some((
            EFFECT_LEDGER_INCOMPLETE.into(),
            format!("{path_str}: TypeScript/JavaScript has no detached-spawn effect extractor"),
        )),
        (
            Language::Go | Language::Python,
            EffectMode::RequireTransaction { effects, kinds }
            | EffectMode::ForbidDetached { effects, kinds },
        ) if !kinds.iter().all(|&k| is_kind_extracted(lang, k))
            || !effects
                .iter()
                .all(|p| is_pattern_extracted(lang, p, registry)) =>
        {
            Some((
                EFFECT_LEDGER_INCOMPLETE.into(),
                format!(
                    "{path_str}: {lang:?} effect extractor does not cover all configured effect patterns or kinds"
                ),
            ))
        }
        (
            Language::Go | Language::Python | Language::Typescript,
            EffectMode::RequireCompanion {
                trigger_effects,
                required_effects,
            },
        ) if !trigger_effects
            .iter()
            .all(|p| is_pattern_extracted(lang, p, registry))
            || !required_effects
                .iter()
                .all(|p| is_pattern_extracted(lang, p, registry)) =>
        {
            Some((
                EFFECT_LEDGER_INCOMPLETE.into(),
                format!(
                    "{path_str}: {lang:?} effect extractor does not cover all companion rule patterns"
                ),
            ))
        }
        _ => None,
    }
}
