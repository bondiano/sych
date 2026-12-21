//! Role route planning: per-role primary and fallback chains, plus optional multi-reviewer
//! panel chains fixed for one run.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::canonical_sha256;
use crate::config::{Models, Role};

/// Ordered profiles per role, primary first; fixed for the whole run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlan {
    pub chains: BTreeMap<Role, Vec<String>>,
    /// Per-slot fallback chains when a multi-reviewer panel is active; omitted when empty so
    /// single-reviewer plans keep identical revisions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewer_panel: Vec<Vec<String>>,
    /// Digest of `chains` (and `reviewer_panel`, when present), recorded with the run.
    pub revision: String,
}

/// Roles a review run calls.
pub const REVIEW_ROLES: [Role; 3] = [Role::Reviewer, Role::Verifier, Role::RiskAuditor];

/// Roles a whole-project review calls (`Explainer` runs the advisory synthesis pass).
pub const PROJECT_REVIEW_ROLES: [Role; 3] = [Role::Reviewer, Role::Verifier, Role::Explainer];

/// The chain of `role` whose primary is `primary`: an exact profile chain wins over the
/// role's, which wins over the provider default. A profile the operator pinned skips the role
/// chain. Chains are flat: a fallback profile's own chain is not followed, so no hop restarts
/// the loop.
pub fn chain(models: &Models, role: Option<Role>, primary: &str) -> Vec<String> {
    let chains = models.fallback.as_ref().map(|f| &f.chains);
    let provider = models.profiles.get(primary).map(|p| p.provider.as_str());
    let fallback = chains.and_then(|c| {
        c.profiles
            .get(primary)
            .or_else(|| role.and_then(|r| c.roles.get(&r)))
            .or_else(|| provider.and_then(|p| c.providers.get(p)))
    });
    let mut out = vec![primary.to_owned()];
    for name in fallback.into_iter().flatten() {
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    out
}

/// One plan for `roles`: every role starts at the pinned `selected` profile when given, else
/// at its `deep_roles` profile on a `deep` run, else at its assigned profile, else at the
/// reviewer's.
pub fn plan(
    models: &Models,
    selected: Option<&str>,
    deep: bool,
    roles: &[Role],
) -> Result<RoutePlan, String> {
    plan_with_panel(models, selected, deep, roles, &[])
}

/// Like [`plan`], also resolving fallback chains for each slot of `panel_slots` when `selected`
/// is `None` and `panel_slots.len() > 1`.
pub fn plan_with_panel(
    models: &Models,
    selected: Option<&str>,
    deep: bool,
    roles: &[Role],
    panel_slots: &[String],
) -> Result<RoutePlan, String> {
    let mut chains = BTreeMap::new();
    for &role in roles {
        let primary = match selected {
            Some(name) => name,
            None => deep
                .then(|| models.deep_roles.get(&role))
                .flatten()
                .or_else(|| models.roles.get(&role))
                .or_else(|| models.roles.get(&Role::Reviewer))
                .ok_or_else(|| format!("models.roles assigns no profile to {role:?}"))?,
        };
        if !models.profiles.contains_key(primary) {
            return Err(format!("unknown model profile `{primary}`"));
        }

        let by_role = selected.is_none().then_some(role);
        chains.insert(role, chain(models, by_role, primary));
    }

    let mut reviewer_panel = Vec::new();
    if selected.is_none() && panel_slots.len() > 1 {
        for slot_profile in panel_slots {
            if !models.profiles.contains_key(slot_profile) {
                return Err(format!("unknown model profile `{slot_profile}`"));
            }

            reviewer_panel.push(chain(models, Some(Role::Reviewer), slot_profile));
        }
    }

    let revision = if reviewer_panel.is_empty() {
        canonical_sha256(&chains)
            .map_err(|e| e.to_string())?
            .to_string()
    } else {
        canonical_sha256(&(&chains, &reviewer_panel))
            .map_err(|e| e.to_string())?
            .to_string()
    };
    Ok(RoutePlan {
        chains,
        reviewer_panel,
        revision,
    })
}
