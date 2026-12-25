//! Indexed neighbours supplement discovery even without LSP facts.

use super::*;
use sych_core::architecture::{File, FileId, Item, ItemId, ItemKind, Model, Reference};
use sych_core::broker::{RelatedContext, build_packets_with_context};

fn index() -> Model {
    let mut model = Model::default();
    let owner = model.tree.root();
    for (i, (name, lines)) in [
        ("src/store.rs", 10),
        ("src/api.rs", 3),
        ("src/tx.rs", 5),
        ("src/generated/bindings.rs", 1),
        (".env.private", 1),
    ]
    .into_iter()
    .enumerate()
    {
        model.files.push(File {
            path: name.into(),
            module: owner,
            test: false,
            lines,
        });
        model.items.push(Item {
            name: format!("item_{i}"),
            owner,
            module: None,
            file: Some(FileId::new(i)),
            kind: ItemKind::Function,
            parent: None,
            trait_impl: false,
            takes_self: false,
            holds_nothing: false,
        });
    }
    // An unchanged caller also uses a helper. The helper references the caller
    // in return. Two other users must never reach the snapshot reader.
    for (source, target) in [(1, 0), (1, 2), (2, 1), (3, 0), (4, 0)] {
        model.references.push(Reference {
            file: FileId::new(source),
            line: 1,
            from: owner,
            holder: Some(ItemId::new(source)),
            item: ItemId::new(target),
            copies: false,
            test: false,
        });
    }
    model.definition_spans.insert(ItemId::new(0), (4, 9));
    model
}

fn packets(model: &Model, limits: Limits, depth: u32) -> Vec<EvidencePacket> {
    let manifest = manifest();
    let mut files = PolicyFiles::default();
    files
        .files
        .insert(path(".sych/rules.yaml"), RULES.as_bytes().to_vec());
    let policy = RepositoryPolicy::parse(&files, &ServerConfig::engine_default()).expect("policy");
    let plan = plan(&snapshot(), &manifest, &policy, &RunFacts::default());
    let related = RelatedContext::from_models(&manifest, [model], depth);
    build_packets_with_context(
        &BrokerInput {
            run_id: RunId(uuid::Uuid::from_u128(1)),
            snapshot_id: &snapshot(),
            policy_snapshot_id: &PolicySnapshotId(sha256(b"policy")),
            access_scope: "local:fixture",
            plan: &plan,
            manifest: &manifest,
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
            limits,
            seed_mode: SeedMode::DiffHunks,
        },
        &Reader::new(),
        &related,
    )
}

fn supporting(packet: &EvidencePacket) -> Vec<&str> {
    packet
        .fragments
        .iter()
        .filter(|f| f.priority == Priority::Supporting)
        .map(|f| f.code_ref.path.as_str())
        .collect()
}

#[test]
fn discovery_walks_resolved_uses_to_the_requested_depth_only() {
    let model = index();
    let off = packets(&model, limits(), 0);
    let direct = packets(&model, limits(), 1);
    let deeper = packets(&model, limits(), 3);
    assert_eq!(supporting(&off[0]), [] as [&str; 0]);
    assert_eq!(supporting(&direct[0]), ["src/api.rs"]);
    assert_eq!(supporting(&deeper[0]), ["src/api.rs", "src/tx.rs"]);
    assert_eq!(direct[0].links[0].relation, Relation::ReferencedBy);
    assert_eq!(off[0].gaps, deeper[0].gaps);
    assert_eq!(off[1..], deeper[1..]);
}

#[test]
fn optional_context_yields_to_the_changed_file() {
    let mut settings = limits();
    settings.max_files = 1;
    let result = packets(&index(), settings, 1);
    assert_eq!(result[0].fragments.len(), 1);
    assert_eq!(result[0].fragments[0].priority, Priority::Required);
    assert!(
        result[0]
            .excluded
            .iter()
            .any(|e| e.reason == "LIMIT_MAX_SOURCE_FILES")
    );
}

#[test]
fn an_outgoing_use_retrieves_the_unchanged_definition() {
    let mut model = index();
    model.references.truncate(1);
    model.references[0].file = FileId::new(0);
    model.references[0].item = ItemId::new(2);
    model.references[0].line = 6;
    model.definition_spans.insert(ItemId::new(2), (2, 4));
    let mut settings = limits();
    settings.max_span_lines = 2;
    let result = packets(&model, settings, 1);
    let definition = result[0]
        .fragments
        .iter()
        .find(|f| f.code_ref.path == path("src/tx.rs"))
        .expect("definition");
    assert_eq!(definition.code_ref.start_line, 2);
    assert_eq!(definition.code_ref.end_line, 3);
    assert_eq!(definition.completeness, Completeness::Partial);
}

#[test]
fn an_excerpt_that_lost_the_reference_does_not_claim_a_link() {
    let mut model = index();
    model.references[0].line = 2;
    let cost = packets(&model, limits(), 0)[0].usage.tokens;
    let mut settings = limits();
    settings.unit_tokens =
        cost + u32::try_from(API.lines().next().expect("first line").len()).expect("short") + 1;
    let result = packets(&model, settings, 1);
    let caller = result[0]
        .fragments
        .iter()
        .find(|f| f.code_ref.path == path("src/api.rs"))
        .expect("caller");
    assert_eq!(caller.code_ref.end_line, 1);
    assert_eq!(result[0].links.len(), 0);
}

#[test]
fn distant_uses_do_not_pull_in_unrelated_definitions() {
    let mut model = index();
    model.references.truncate(1);
    model.references[0].file = FileId::new(0);
    model.references[0].item = ItemId::new(2);
    model.definition_spans.insert(ItemId::new(2), (2, 4));
    // The change starts at line 6. Only the latter reference is in the
    // three lines of surrounding hunk context.
    model.references[0].line = 1;
    assert_eq!(
        supporting(&packets(&model, limits(), 1)[0]),
        [] as [&str; 0]
    );
    model.references[0].line = 4;
    assert_eq!(supporting(&packets(&model, limits(), 1)[0]), ["src/tx.rs"]);
}
