//! Rule suggestions from feedback, without a model: how people judged a rule's findings, and how
//! the unjudged findings of merged changes settled, become a proposed edit of
//! `.sych/rules.yaml` that a maintainer applies by a pull request of their own. Only the findings
//! of a rule's current version count, so a version bump starts its count afresh. Nothing here
//! reads feedback text: the edit is built only from the current policy, counts, dates and a
//! directory glob, so a rationale cannot reach the rules the next review trusts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::api::Suggestion;
use crate::config::{Rule, RuleException, RuleKind};
use crate::{SchemaVersion, Timestamp, derived_uuid, glob_match};

/// Feedback older than this does not count.
pub const WINDOW_DAYS: i64 = 90;
/// Fewer outcomes against a rule in a directory than this say nothing.
const MIN_AGAINST: i64 = 5;
/// An exception for a directory: false positive or won't fix share in percent.
const EXCEPTION_SHARE: i64 = 60;
/// Outcomes before a rule may be demoted, promoted or retired.
const MIN_OUTCOMES: i64 = 10;
/// A demotion: false positive share in percent.
const DEMOTE_SHARE: i64 = 50;
/// A promotion: the least useful or resolved share and the most false positive share, in percent.
const PROMOTE_SHARE: i64 = 85;
const PROMOTE_FALSE: i64 = 10;
/// A retirement: false positive, won't fix or not useful share in percent.
const RETIRE_SHARE: i64 = 70;
const DAY: i64 = 86_400;

/// The version of each rule of a run's policy, stored with the run: lineage records it on the
/// run's findings, so suggestions count only the findings of a rule's current version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleVersions {
    pub schema_version: SchemaVersion,
    pub rules: BTreeMap<String, u32>,
}

/// An outcome of a finding of a rule: a person's latest judgement of it or, for a finding of a
/// merged change nobody judged, how it settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgedFinding {
    pub finding_id: i64,
    pub rule_id: String,
    /// The version of the rule that produced the finding; `None` if recorded before versions were.
    pub rule_version: Option<u32>,
    pub path: Option<String>,
    /// `USEFUL`, `NOT_USEFUL`, `FALSE_POSITIVE` or `WONT_FIX`; for an unjudged finding of a merged
    /// change `RESOLVED` (for the rule) or `OPEN` (left open at merge: half a judgement against).
    pub judgement: String,
}

/// Outcomes of a rule's findings. Weights are in halves: an outcome counts two, a finding left
/// open at merge one.
#[derive(Default)]
struct Tally {
    useful: i64,
    false_positive: i64,
    wont_fix: i64,
    not_useful: i64,
    open: i64,
    findings: Vec<i64>,
    paths: Vec<String>,
}

impl Tally {
    fn of<'a>(outcomes: impl IntoIterator<Item = &'a JudgedFinding>) -> Self {
        let mut t = Self::default();
        for j in outcomes {
            t.add(j);
        }
        t
    }

    fn add(&mut self, j: &JudgedFinding) {
        let count = match j.judgement.as_str() {
            "USEFUL" | "RESOLVED" => &mut self.useful,
            "FALSE_POSITIVE" => &mut self.false_positive,
            "WONT_FIX" => &mut self.wont_fix,
            "NOT_USEFUL" => &mut self.not_useful,
            "OPEN" => &mut self.open,
            _ => return,
        };
        *count += 1;
        if !self.findings.contains(&j.finding_id) {
            self.findings.push(j.finding_id);
        }

        if let Some(path) = &j.path {
            self.paths.push(path.clone());
        }
    }

    fn outcomes(&self) -> i64 {
        self.useful + self.false_positive + self.wont_fix + self.not_useful + self.open
    }

    /// The weight of `whole` outcomes and of the open findings, in halves.
    fn against(&self, whole: i64) -> i64 {
        2 * whole + self.open
    }

    fn weight(&self) -> i64 {
        self.against(self.outcomes() - self.open)
    }

    /// Whether `halves` are at least `percent` of all outcomes.
    fn share(&self, halves: i64, percent: i64) -> bool {
        halves * 100 >= percent * self.weight()
    }
}

/// `dir/**` of a path in a directory, unless the directory itself reads as a glob.
pub(crate) fn directory_glob(path: &str) -> Option<String> {
    let (dir, _) = path.rsplit_once('/')?;
    let plain = !dir.is_empty() && !dir.contains(['*', '?', '[', ']', '{', '}']);
    plain.then(|| format!("{dir}/**"))
}

fn fingerprint(repository_id: i64, rule: &Rule, kind: &str, glob: &str) -> String {
    let version = rule.version.to_string();
    let repository = repository_id.to_string();
    derived_uuid(&["suggestion", &repository, &rule.id, &version, kind, glob]).to_string()
}

fn yaml<T: serde::Serialize>(header: &str, value: &T) -> String {
    let body = serde_saphyr::to_string(&[value]).unwrap_or_default();
    format!("# .sych/rules.yaml: {header}\n{body}")
}

/// A suggestion of `kind` for `rule` backed by the outcomes in `t`.
fn suggestion(
    repository_id: i64,
    rule: &Rule,
    kind: &str,
    paths: Vec<String>,
    against: i64,
    t: &Tally,
    yaml: String,
) -> Suggestion {
    let glob = paths.first().map_or("", String::as_str);
    Suggestion {
        fingerprint: fingerprint(repository_id, rule, kind, glob),
        rule_id: rule.id.clone(),
        rule_version: rule.version,
        kind: kind.into(),
        paths,
        against,
        judged: t.outcomes(),
        finding_ids: t.findings.clone(),
        yaml,
        state: "PENDING".into(),
        pull_request: None,
    }
}

/// Path globs of the rule's exceptions in force at `now`.
fn live(rule: &Rule, now: Timestamp) -> impl Iterator<Item = &str> {
    (rule.exceptions.iter())
        .filter(move |e| e.expires_at.is_none_or(|end| end > now))
        .flat_map(|e| e.paths.iter().map(String::as_str))
}

/// Suggestions for the rules of the current policy from `judged`, which the caller limits to
/// the last `WINDOW_DAYS`. `author` signs a proposed exception; `now` dates it.
pub fn suggest(
    repository_id: i64,
    rules: &[Rule],
    judged: &[JudgedFinding],
    author: &str,
    now: Timestamp,
) -> Vec<Suggestion> {
    let mut by_rule: BTreeMap<&str, Vec<&JudgedFinding>> = BTreeMap::new();
    for j in judged {
        by_rule.entry(&j.rule_id).or_default().push(j);
    }
    let mut out = Vec::new();
    for rule in rules {
        // A finding recorded before versions were can only be of a rule never bumped.
        let own: Vec<&JudgedFinding> = (by_rule.get(rule.id.as_str()).into_iter().flatten())
            .filter(|j| j.rule_version.unwrap_or(1) == rule.version)
            .copied()
            .collect();
        if own.is_empty() {
            continue;
        }

        let exceptions = exceptions(repository_id, rule, &own, author, now);
        // Repository-wide, only what no exception, suggested or in force, answers already.
        let excepted: Vec<&str> = (exceptions.iter().flat_map(|s| &s.paths))
            .map(String::as_str)
            .chain(live(rule, now))
            .collect();
        let outside = |j: &&&JudgedFinding| {
            !(j.path.as_deref()).is_some_and(|p| excepted.iter().any(|g| glob_match(g, p)))
        };
        let rest = Tally::of(own.iter().filter(outside).copied());
        out.extend(repository_wide(
            repository_id,
            rule,
            &Tally::of(own.iter().copied()),
            &rest,
        ));
        out.extend(exceptions);
    }
    out
}

/// `DEMOTE` a noisy required rule or `RETIRE` a noisy preference from the outcomes outside the
/// rule's exceptions, `rest`; `PROMOTE` an optional invariant all of whose outcomes back it.
fn repository_wide(
    repository_id: i64,
    rule: &Rule,
    all: &Tally,
    rest: &Tally,
) -> Option<Suggestion> {
    let enough = |t: &Tally| t.weight() >= 2 * MIN_OUTCOMES;
    let edited = |required: bool| {
        let r = Rule {
            required,
            version: rule.version + 1,
            ..rule.clone()
        };
        yaml(&format!("replace rule {}", rule.id), &r)
    };
    let (kind, t, against, text) = match (rule.kind, rule.required) {
        (RuleKind::Preference, _) => {
            let against = rest.false_positive + rest.wont_fix + rest.not_useful;
            if !(enough(rest) && rest.share(rest.against(against), RETIRE_SHARE)) {
                return None;
            }

            let (id, version) = (&rule.id, rule.version);
            let text = format!("# .sych/rules.yaml: remove rule {id} (version {version})\n");
            ("RETIRE", rest, against + rest.open, text)
        }
        (RuleKind::Invariant, true) => {
            let against = rest.false_positive;
            if !(enough(rest) && rest.share(rest.against(against), DEMOTE_SHARE)) {
                return None;
            }

            ("DEMOTE", rest, against + rest.open, edited(false))
        }
        (RuleKind::Invariant, false) => {
            let proven = enough(all)
                && all.share(2 * all.useful, PROMOTE_SHARE)
                && 2 * all.false_positive * 100 <= PROMOTE_FALSE * all.weight();
            // A required rule declares its severity; Sych does not pick one for it.
            if !proven || rule.severity_on_violation.is_none() {
                return None;
            }

            ("PROMOTE", all, all.outcomes() - all.useful, edited(true))
        }
    };
    Some(suggestion(
        repository_id,
        rule,
        kind,
        Vec::new(),
        against,
        t,
        text,
    ))
}

/// An expiring exception for each directory where the rule's findings were mostly judged
/// against, unless one in force already covers every judged path there.
fn exceptions(
    repository_id: i64,
    rule: &Rule,
    own: &[&JudgedFinding],
    author: &str,
    now: Timestamp,
) -> Vec<Suggestion> {
    let mut by_dir: BTreeMap<String, Tally> = BTreeMap::new();
    for j in own {
        if let Some(glob) = j.path.as_deref().and_then(directory_glob) {
            by_dir.entry(glob).or_default().add(j);
        }
    }
    let live: Vec<&str> = live(rule, now).collect();
    let today = now.as_second() / DAY * DAY;
    let mut out = Vec::new();
    for (glob, t) in by_dir {
        let against = t.false_positive + t.wont_fix;
        let halves = t.against(against);
        let covered = (t.paths.iter()).all(|path| live.iter().any(|g| glob_match(g, path)));
        if covered || halves < 2 * MIN_AGAINST || !t.share(halves, EXCEPTION_SHARE) {
            continue;
        }

        let exception = RuleException {
            paths: vec![glob.clone()],
            reason: format!(
                "{} of {} outcomes of {} findings under {glob} were false positive, won't fix \
                 or left open at merge in the {WINDOW_DAYS} days to {}",
                against + t.open,
                t.outcomes(),
                rule.id,
                Timestamp::from_second(today)
                    .map_or_else(|_| String::new(), |d| d.strftime("%Y-%m-%d").to_string())
            ),
            owner: rule.owner.clone(),
            author: author.to_owned(),
            expires_at: Timestamp::from_second(today + WINDOW_DAYS * DAY).ok(),
            until: None,
        };
        let header = format!("add to the exceptions of rule {}", rule.id);
        let text = yaml(&header, &exception);
        out.push(suggestion(
            repository_id,
            rule,
            "EXCEPTION",
            vec![glob],
            against + t.open,
            &t,
            text,
        ));
    }
    out
}

#[cfg(test)]
mod tests;
