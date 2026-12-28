use std::fs;
use std::path::Path;
use std::process::ExitCode;

use sych_adapters::github::{
    FetchedPull, FetchedPullFiles, GithubReader, GithubRepoTarget, ReviewFetchLimits,
    parse_github_repo, resolve_github_token,
};
use sych_core::config::{EffectiveConfig, POLICY_DIR};
use sych_core::learn::{
    self, Appended, Cluster, FilterStats, HumanCluster, HumanLearnAnswer, LearnAnswer,
};
use sych_core::model::Purpose;
use sych_core::scm::{ScmError, ScmErrorKind};
use sych_core::{RepoPath, Timestamp};
use sych_storage::{BoundRepository, Storage};

use crate::args::{ConfigLearnArguments, LearnSource, ModelSelection};
use crate::config;
use crate::errors::Failure;
use crate::oneoff::OneOff;
use crate::storage::{block_on, load_local_store_config, review_store_config};

const DAY: i64 = 86_400;

fn pick(all: Vec<BoundRepository>, named: Option<&str>) -> anyhow::Result<BoundRepository> {
    let listed: Vec<String> = all.iter().map(|r| r.full_name.clone()).collect();
    let mut found: Vec<BoundRepository> = all
        .into_iter()
        .filter(|r| named.is_none_or(|n| r.full_name.eq_ignore_ascii_case(n)))
        .collect();
    match (found.len(), named) {
        (1, _) => Ok(found.remove(0)),
        (0, Some(n)) => Err(Failure::invalid(format!("the store holds no repository {n}")).into()),
        (0, None) => Err(Failure::invalid(
            "the store holds no reviewed repository: settled findings live in the server's store \
             (pass the server's --config)",
        )
        .into()),
        _ => Err(Failure::invalid(format!(
            "the store holds several repositories ({}); pick one with --repository",
            listed.join(", ")
        ))
        .into()),
    }
}

fn describe(c: &Cluster) -> String {
    let words: Vec<&str> = c.words.iter().map(String::as_str).collect();
    format!(
        "{} {:?} under {} ({}): {} findings on {} changes",
        c.id,
        c.category,
        c.glob,
        words.join(" "),
        c.findings.len(),
        c.changes
    )
}

fn describe_human(c: &HumanCluster) -> String {
    let words: Vec<&str> = c.words.iter().map(String::as_str).collect();
    format!(
        "{} under {} ({}): {} comments across {} PRs ({} reviewers)",
        c.id,
        c.glob,
        words.join(" "),
        c.comments.len(),
        c.distinct_prs,
        c.distinct_authors
    )
}

fn map_scm_error(err: &ScmError) -> Failure {
    match err.kind {
        ScmErrorKind::Unauthorized => Failure::permission(format!(
            "GitHub read failed ({err}); ensure GH_TOKEN/GITHUB_TOKEN or `gh auth login` has \
             read access (`pull_requests: read` / `repo` for private repositories)"
        )),
        ScmErrorKind::RateLimited => match err.retry_after_seconds {
            Some(secs) => Failure::no_result(format!(
                "GitHub API rate limit reached ({err}); retry after {secs}s"
            )),
            None => Failure::no_result(format!("GitHub API rate limit reached ({err})")),
        },
        ScmErrorKind::NotFound | ScmErrorKind::UnsupportedCapability => {
            Failure::invalid(format!("GitHub read failed ({err})"))
        }
        _ => Failure::no_result(format!("GitHub read failed ({err})")),
    }
}

/// Checks `.sych/` and target paths before writing so symlinks are never followed.
fn check_write_targets(repo: &Path, paths: &[&RepoPath]) -> anyhow::Result<()> {
    let dir = repo.join(POLICY_DIR);
    if fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink() || !m.is_dir()) {
        return Err(Failure::invalid(format!(
            "{} is a symlink or not a directory; not followed",
            dir.display()
        ))
        .into());
    }

    for path in paths {
        let target = repo.join(path.as_str());
        if let Ok(meta) = fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() {
                return Err(Failure::invalid(format!("{path} is a symlink; not followed")).into());
            }

            if meta.is_dir() {
                return Err(Failure::invalid(format!("{path} is a directory")).into());
            }
        }
    }
    Ok(())
}

/// Checks `.sych/` and target files before writing so symlinks are never followed.
fn write_appended(repo: &Path, files: &[Appended]) -> anyhow::Result<()> {
    let paths: Vec<&RepoPath> = files.iter().map(|f| &f.path).collect();
    check_write_targets(repo, &paths)?;

    for file in files {
        let target = repo.join(file.path.as_str());
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }

        fs::write(&target, &file.after).map_err(|err| {
            Failure::no_result(format!("cannot write {}: {err}", target.display()))
        })?;
        eprintln!("wrote {}", file.path);
    }
    Ok(())
}

fn report_filter_stats(stats: &FilterStats) {
    let mut parts = Vec::new();
    if stats.duplicates > 0 {
        parts.push(format!("{} duplicate(s)", stats.duplicates));
    }

    if stats.sych_own > 0 {
        parts.push(format!("{} Sych comment(s)", stats.sych_own));
    }

    if stats.bots > 0 {
        parts.push(format!("{} bot comment(s)", stats.bots));
    }

    if stats.pr_author_replies > 0 {
        parts.push(format!("{} PR author reply(ies)", stats.pr_author_replies));
    }

    if stats.secret_paths > 0 {
        parts.push(format!("{} secret-path comment(s)", stats.secret_paths));
    }

    if stats.non_actionable > 0 {
        parts.push(format!("{} non-actionable chatter", stats.non_actionable));
    }

    if !parts.is_empty() {
        eprintln!(
            "filtered {} of {} review comments (excluded: {}; kept: {})",
            stats.raw_comments.saturating_sub(stats.kept),
            stats.raw_comments,
            parts.join(", "),
            stats.kept
        );
    }
}

/// Prints the proposed `.sych/` diff of recurring settled findings or recurring human review
/// comments; `--write` appends it. No cluster, or `--models fake`, makes no model call.
pub fn run(args: &ConfigLearnArguments) -> anyhow::Result<ExitCode> {
    match args.source {
        LearnSource::Findings => run_findings(args),
        LearnSource::HumanReviews => run_human_reviews(args),
    }
}

fn run_findings(args: &ConfigLearnArguments) -> anyhow::Result<ExitCode> {
    let config = config::local_path(args.config.as_deref())?;
    let effective = config::effective(config.as_deref(), Some(&args.repo))?;
    let files = config::read_policy_dir(&args.repo)
        .map_err(|err| Failure::invalid(format!("cannot read {POLICY_DIR}: {err}")))?;
    let store = load_local_store_config(args.config.as_deref())?;
    let since = Timestamp::now().as_second() - i64::from(args.since) * DAY;
    let proposal = block_on(async {
        let storage = Storage::open(&store).await?;
        let repository = pick(
            storage.bound_repositories().await?,
            args.repository.as_deref(),
        )?;
        let settled = storage
            .settled_unruled_findings(repository.id, since)
            .await?;
        let clusters = learn::clusters(&settled, args.min_occurrences as usize);
        if clusters.is_empty() {
            eprintln!(
                "No recurring pattern in {}: none of its {} settled findings without a rule in \
                 the last {} days is in a cluster of {} or more on at least two changes. No \
                 model was called.",
                repository.full_name,
                settled.len(),
                args.since,
                args.min_occurrences
            );
            return anyhow::Ok(None);
        }

        eprintln!(
            "Recurring settled findings without a rule in {}:",
            repository.full_name
        );
        for c in &clusters {
            eprintln!("  {}", describe(c));
        }
        if args.models == ModelSelection::Fake {
            eprintln!("--models fake: the clusters only, no model was called.");
            return Ok(None);
        }

        let path = config
            .as_deref()
            .ok_or_else(|| Failure::invalid("config learn needs --config with a model profile"))?;
        let server = &effective.server;
        let oneoff = OneOff::new(
            path,
            server,
            &args.models,
            Purpose::ConfigLearn,
            "config-learn",
        )?;
        let repo = &effective.repository;
        let prompt = learn::prompt(&clusters, &repo.rules, &repo.effects);
        let called = oneoff
            .structured::<LearnAnswer>(&storage, &prompt, "config_learn")
            .await?;
        let answer = called.value.map_err(|e| {
            Failure::no_result(format!(
                "no usable answer from the model (run {}): {e:?}",
                called.run_id
            ))
        })?;
        Ok(Some(learn::propose(
            &files, server, repo, &clusters, &answer,
        )))
    })??;
    let Some(proposal) = proposal else {
        return Ok(ExitCode::SUCCESS);
    };

    for rejected in &proposal.rejected {
        eprintln!("left out: {rejected}");
    }
    for accepted in &proposal.accepted {
        eprintln!("proposed: {accepted}");
    }
    if proposal.files.is_empty() {
        eprintln!("No entry to propose.");
    }

    for file in &proposal.files {
        print!("{}", file.diff());
    }
    if args.write {
        write_appended(&args.repo, &proposal.files)?;
    }

    Ok(ExitCode::SUCCESS)
}

fn report_human_analysis(
    full_name: &str,
    since_days: u32,
    min_occurrences: u32,
    pulls_len: usize,
    gaps: &[String],
    report: &learn::HumanClusterReport,
) {
    report_filter_stats(&report.stats);
    for conflict in &report.conflicts {
        eprintln!(
            "conflict in cluster {}: PR #{} ({}) and PR #{} ({}) give opposing guidance on [{}] \
             — review manually",
            conflict.cluster_id,
            conflict.comment_a_pr,
            conflict.comment_a_permalink,
            conflict.comment_b_pr,
            conflict.comment_b_permalink,
            conflict.shared_terms.join(", ")
        );
    }
    for overlap in &report.overlaps {
        eprintln!(
            "overlap: cluster {} overlaps existing rule {} ({}) on [{}] — review manually",
            overlap.cluster_id,
            overlap.existing_rule_id,
            overlap.existing_rule_title,
            overlap.shared_terms.join(", ")
        );
    }
    if report.clusters.is_empty() {
        let partial_note = if gaps.is_empty() {
            ""
        } else {
            " (history was partially fetched; see warnings above)"
        };
        eprintln!(
            "No recurring human review pattern in {full_name}{partial_note}: read {pulls_len} \
             closed PR(s) and {} actionable comment(s) in the last {since_days} days; none met \
             {min_occurrences} or more independent PRs. No model was called.",
            report.stats.kept
        );
        return;
    }

    eprintln!(
        "Recurring human review comments in {full_name} ({pulls_len} closed PR(s) in the last \
         {since_days} days):"
    );
    for c in &report.clusters {
        eprintln!("  {}", describe_human(c));
    }
    if report.omitted_clusters > 0 {
        eprintln!(
            "  ({} additional eligible cluster(s) omitted by the cluster cap)",
            report.omitted_clusters
        );
    }
}

fn report_human_proposal(report: &learn::HumanClusterReport, proposal: &learn::HumanProposal) {
    for rejected in &proposal.rejected {
        eprintln!("left out: {rejected}");
    }
    for overlap in &proposal.overlaps {
        if let Some(proposed_id) = &overlap.proposed_rule_id {
            eprintln!(
                "overlap: proposed rule {proposed_id} (cluster {}) overlaps existing rule {} ({}) \
                 on [{}] — review manually",
                overlap.cluster_id,
                overlap.existing_rule_id,
                overlap.existing_rule_title,
                overlap.shared_terms.join(", ")
            );
        }
    }
    for (accepted, preview) in proposal.accepted.iter().zip(&proposal.previews) {
        eprintln!("proposed: {accepted}");
        if report
            .conflicts
            .iter()
            .any(|c| c.cluster_id == preview.cluster_id)
        {
            eprintln!(
                "  warning: cluster {} had conflicting reviewer guidance; review manually before \
                 adoption",
                preview.cluster_id
            );
        }

        for (pr, url) in &preview.supporting_permalinks {
            if !url.is_empty() {
                eprintln!("  supporting comment (PR #{pr}): {url}");
            }
        }

        let matched = if preview.matched_prs.is_empty() {
            "none".to_owned()
        } else {
            preview
                .matched_prs
                .iter()
                .map(|pr| format!("#{pr}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        eprintln!(
            "  scope coverage (path filters only; actual violations require evaluation): selects \
             {} of {} historical PR(s) ({matched}) for paths [{}]",
            preview.matched_prs.len(),
            preview.total_historical_prs,
            preview.paths.join(", ")
        );
    }
    if proposal.files.is_empty() {
        eprintln!("No entry to propose.");
    }
}

struct GithubFetch<'a> {
    reader: &'a GithubReader,
    target: &'a GithubRepoTarget,
    limits: &'a ReviewFetchLimits,
}

fn call_human_learn_model(
    models: &ModelSelection,
    config: Option<&Path>,
    effective: &EffectiveConfig,
    report: &learn::HumanClusterReport,
    fetch: &GithubFetch<'_>,
    pulls: &[FetchedPull],
) -> anyhow::Result<(HumanLearnAnswer, FetchedPullFiles)> {
    let path = config.ok_or_else(|| {
        Failure::invalid("config learn needs --config or a user config with a model profile")
    })?;
    let server = &effective.server;
    let oneoff = OneOff::new(path, server, models, Purpose::ConfigLearn, "config-learn")?;
    let store = review_store_config(path, server)?;
    let prompt = learn::human_prompt(
        &report.clusters,
        &report.conflicts,
        &effective.repository.rules,
    );

    block_on(async {
        let storage = Storage::open_local(&store).await?;
        let called = oneoff
            .structured::<HumanLearnAnswer>(&storage, &prompt, "config_learn_human")
            .await?;
        let answer = called.value.map_err(|e| {
            Failure::no_result(format!(
                "no usable answer from the model (run {}): {e:?}",
                called.run_id
            ))
        })?;
        let pull_files = if answer.candidates.is_empty() {
            FetchedPullFiles::default()
        } else {
            fetch
                .reader
                .pull_changed_paths(&fetch.target.owner, &fetch.target.repo, pulls, fetch.limits)
                .await
                .map_err(|e| map_scm_error(&e))?
        };
        anyhow::Ok((answer, pull_files))
    })?
}

fn run_human_reviews(args: &ConfigLearnArguments) -> anyhow::Result<ExitCode> {
    let raw_repo = args.repository.as_deref().ok_or_else(|| {
        Failure::invalid(
            "--source human-reviews requires --repository OWNER/REPO (or a GitHub repository URL)",
        )
    })?;
    let target = parse_github_repo(raw_repo).map_err(Failure::invalid)?;
    let config = config::local_path(args.config.as_deref())?;
    let effective = config::effective(config.as_deref(), Some(&args.repo))?;
    let files = config::read_policy_dir(&args.repo)
        .map_err(|err| Failure::invalid(format!("cannot read {POLICY_DIR}: {err}")))?;
    let since = Timestamp::now().as_second() - i64::from(args.since) * DAY;
    let token = resolve_github_token(&target.host);
    let limits = ReviewFetchLimits::default();

    let reader = GithubReader::new(&target.api_base, token).map_err(|e| map_scm_error(&e))?;
    let history =
        block_on(reader.closed_pr_review_history(&target.owner, &target.repo, since, &limits))?
            .map_err(|e| map_scm_error(&e))?;

    for gap in &history.gaps {
        eprintln!("warning: partially fetched history: {gap}");
    }

    let report = learn::analyze_human_comments(
        &history.comments,
        &effective.repository.rules,
        args.min_occurrences as usize,
    );
    report_human_analysis(
        &target.full_name,
        args.since,
        args.min_occurrences,
        history.pulls.len(),
        &history.gaps,
        &report,
    );
    if report.clusters.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }

    if args.models == ModelSelection::Fake {
        eprintln!("--models fake: eligible clusters only, no model was called.");
        return Ok(ExitCode::SUCCESS);
    }

    if args.write {
        check_write_targets(
            &args.repo,
            &[&effective.repository.config.policy.rules_file],
        )?;
    }

    let fetch = GithubFetch {
        reader: &reader,
        target: &target,
        limits: &limits,
    };
    let (answer, pull_files) = call_human_learn_model(
        &args.models,
        config.as_deref(),
        &effective,
        &report,
        &fetch,
        &history.pulls,
    )?;

    for gap in &pull_files.gaps {
        eprintln!("warning: partially fetched history: {gap}");
    }

    let proposal = learn::propose_human(
        &files,
        &effective.server,
        &effective.repository,
        &report.clusters,
        &answer,
        &pull_files.changes,
    );
    report_human_proposal(&report, &proposal);

    for file in &proposal.files {
        print!("{}", file.diff());
    }
    if args.write {
        write_appended(&args.repo, &proposal.files)?;
    }

    Ok(ExitCode::SUCCESS)
}
