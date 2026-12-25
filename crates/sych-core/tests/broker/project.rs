//! Whole-file seeding tests for `--project` context packets.

use sych_core::broker::{BrokerInput, Priority, SeedMode, build_packets};
use sych_core::config::{PolicyFiles, RepositoryPolicy, ServerConfig};
use sych_core::effects::EffectLedger;
use sych_core::{PolicySnapshotId, RunFacts, RunId, SourceSide, plan, sha256};

use super::{Reader, limits, manifest, path, snapshot, with_access};

#[test]
fn whole_file_seeding_includes_full_head_without_diff_hunks() {
    let reader = Reader::new();
    let mut m = manifest();
    // Simulate a project snapshot where only HEAD exists and no diff hunks are needed.
    m.files[0].old = None;
    m.files[0].hunks.clear();
    let policy = RepositoryPolicy::parse(&PolicyFiles::default(), &ServerConfig::engine_default())
        .expect("policy");
    let plan = plan(&snapshot(), &m, &policy, &RunFacts::default());
    let policy_id = PolicySnapshotId(sha256(b"policy"));
    let facts = [with_access(&reader)];
    let input = BrokerInput {
        run_id: RunId(uuid::Uuid::from_u128(2)),
        snapshot_id: &snapshot(),
        policy_snapshot_id: &policy_id,
        access_scope: "local:fixture",
        plan: &plan,
        manifest: &m,
        facts: &facts,
        syntax: &[],
        ci: &[],
        head_compiled: false,
        ledger: &EffectLedger::default(),
        lint: &[],
        architecture: &[],
        db_schema: &[],
        error_contracts: None,
        deploy_context: None,
        invariants: None,
        limits: limits(),
        seed_mode: SeedMode::WholeFile,
    };
    let packets = build_packets(&input, &reader);
    let discovery = &packets[0];
    assert!(
        discovery
            .fragments
            .iter()
            .all(|f| f.code_ref.side == SourceSide::Head),
        "whole-file mode never seeds DiffBase"
    );
    assert!(
        discovery.fragments.iter().any(|f| {
            f.priority == Priority::Required
                && f.code_ref.path == path("src/store.rs")
                && f.code_ref.start_line == 1
                && f.reason_selected.iter().any(|r| r == "file content (head)")
        }),
        "full head file seeded as required: {:?}",
        discovery.fragments
    );
    assert!(
        discovery
            .fragments
            .iter()
            .any(|f| f.code_ref.path == path("src/tx.rs")),
        "depth-1 neighbours are still included"
    );
}

#[test]
fn split_whole_file_chunks_stay_in_monotonic_line_order() {
    // 10 lines split into 4 spans (3 + 3 + 3 + 1 lines); budget fits two 3-line spans (not three),
    // so the 1-line tail must stay on chunk 1 instead of backfilling chunk 0 out of order.
    let reader = Reader::new();
    let mut m = manifest();
    m.files[0].old = None;
    m.files[0].hunks.clear();
    let policy = RepositoryPolicy::parse(&PolicyFiles::default(), &ServerConfig::engine_default())
        .expect("policy");
    let plan = plan(&snapshot(), &m, &policy, &RunFacts::default());
    let policy_id = PolicySnapshotId(sha256(b"policy"));
    let mut lim = limits();
    lim.max_span_lines = 3;
    lim.unit_tokens = 120;
    lim.request_tokens = 120;
    let input = BrokerInput {
        run_id: RunId(uuid::Uuid::from_u128(3)),
        snapshot_id: &snapshot(),
        policy_snapshot_id: &policy_id,
        access_scope: "local:fixture",
        plan: &plan,
        manifest: &m,
        facts: &[],
        syntax: &[],
        ci: &[],
        head_compiled: false,
        ledger: &EffectLedger::default(),
        lint: &[],
        architecture: &[],
        db_schema: &[],
        error_contracts: None,
        deploy_context: None,
        invariants: None,
        limits: lim,
        seed_mode: SeedMode::WholeFile,
    };
    let packets = build_packets(&input, &reader);
    assert!(
        packets.len() >= 2,
        "expected file to split across chunks, got {}",
        packets.len()
    );
    let ranges: Vec<(usize, u32, u32)> = packets
        .iter()
        .enumerate()
        .flat_map(|(chunk, p)| {
            p.fragments
                .iter()
                .filter(|f| f.priority == Priority::Required)
                .map(move |f| (chunk, f.code_ref.start_line, f.code_ref.end_line))
        })
        .collect();
    for pair in ranges.windows(2) {
        assert!(
            pair[0].2 < pair[1].1,
            "required chunks must remain strictly line-ordered without backfilling earlier chunks: {ranges:?}"
        );
    }
}
