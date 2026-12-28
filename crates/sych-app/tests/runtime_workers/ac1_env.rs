//! AC1: Clean environment preparation from approved target-branch recipe, warm template reuse,
//! cache invalidation on image/deps/seed/recipe change, and template expiry reclamation.

use sych_adapters::execution::{
    CleanFixturePreparer, TemplateCache, load_approved_recipe, resolve_environment_spec,
};
use sych_adapters::git::LocalSnapshot;
use sych_core::config::ExecutionProfile;
use sych_core::runtime_env::{EnvironmentPrepMode, EnvironmentRecipe, TemplateState};
use sych_core::{EnvironmentId, SourceSide};
use sych_storage::UpsertTemplate;

use super::helpers::{
    FixtureRepo, TEST_IMAGE_V2, TestServer, advance, lock_clock, now, sample_execution,
    write_and_commit,
};

#[tokio::test]
async fn ac1_clean_prep_warm_reuse_and_invalidation_on_all_inputs() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1000);
    let snap = repo.snapshot();
    let exec = sample_execution(true, 8);
    let profile = exec.profiles.get("orders-check").expect("profile");
    let recipe =
        load_approved_recipe(&snap, "orders-db", "orders-check", &exec).expect("approved recipe");
    let spec = resolve_environment_spec(&snap, SourceSide::Head, &recipe, "orders-check", profile)
        .expect("spec");

    let cache_dir = tempfile::tempdir().expect("cache");
    let cache = TemplateCache::new(cache_dir.path().to_path_buf());

    let cold = cache
        .prepare_or_reuse(
            "tenant-a",
            "repo:tenant-a/orders",
            &spec,
            &recipe,
            &snap,
            &CleanFixturePreparer,
            now(),
        )
        .expect("cold prep");
    assert_eq!(cold.mode, EnvironmentPrepMode::ColdPrepared);
    assert!(cold.template_dir.join("fixtures/orders.sqlite").is_file());

    let warm = cache
        .prepare_or_reuse(
            "tenant-a",
            "repo:tenant-a/orders",
            &spec,
            &recipe,
            &snap,
            &CleanFixturePreparer,
            now(),
        )
        .expect("warm reuse");
    assert_eq!(warm.mode, EnvironmentPrepMode::WarmReused);
    assert_eq!(warm.environment_id, cold.environment_id);

    let srv = TestServer::start(exec.clone()).await;
    let tpl = UpsertTemplate {
        tenant_id: "tenant-a",
        access_scope: "repo:tenant-a/orders",
        environment_id: &cold.environment_id,
        profile_name: "orders-check",
        recipe_name: "orders-db",
        platform: "linux/amd64",
        image: &profile.image,
        seed: spec.seed.as_deref(),
        prep_duration_ms: cold.prep_duration_ms,
        ttl_seconds: 3600,
    };
    assert_eq!(
        srv.app
            .storage
            .upsert_environment_template(&tpl, now())
            .await
            .expect("upsert 1")
            .reuse_count,
        0
    );
    assert_eq!(
        srv.app
            .storage
            .upsert_environment_template(&tpl, now())
            .await
            .expect("upsert 2")
            .reuse_count,
        1
    );

    assert_invalidation_cases(&cache, &snap, &recipe, profile, &cold.environment_id);

    advance(4000);
    assert!(cache.reclaim_expired(now()) >= 2);
    let reaped = srv.app.storage.reap_assignments(now()).await.expect("reap");
    assert_eq!(reaped.expired_templates, 1);
    let stored = srv
        .app
        .storage
        .get_environment_template("tenant-a", "repo:tenant-a/orders", &cold.environment_id)
        .await
        .expect("get")
        .expect("template");
    assert_eq!(stored.state, TemplateState::Expired);
}

fn assert_invalidation_cases(
    cache: &TemplateCache,
    snap: &LocalSnapshot,
    recipe: &EnvironmentRecipe,
    profile: &ExecutionProfile,
    base_id: &EnvironmentId,
) {
    let mut img_profile = profile.clone();
    img_profile.image = TEST_IMAGE_V2.into();
    let img_spec =
        resolve_environment_spec(snap, SourceSide::Head, recipe, "orders-check", &img_profile)
            .expect("img spec");
    assert_ne!(&img_spec.environment_id(), base_id);
    let img_prep = cache
        .prepare_or_reuse(
            "tenant-a",
            "repo:tenant-a/orders",
            &img_spec,
            recipe,
            snap,
            &CleanFixturePreparer,
            now(),
        )
        .expect("img cold prep");
    assert_eq!(img_prep.mode, EnvironmentPrepMode::ColdPrepared);

    let mut seed_recipe = recipe.clone();
    seed_recipe.seed = Some("orders-seed-v2".into());
    assert_ne!(
        &resolve_environment_spec(
            snap,
            SourceSide::Head,
            &seed_recipe,
            "orders-check",
            profile
        )
        .expect("seed spec")
        .environment_id(),
        base_id
    );

    let mut repo_dep = FixtureRepo::new(1000);
    repo_dep.head_sha = write_and_commit(
        &repo_dep.path,
        &[("deps.lock", "sqlite=3.47.0\nservice=1.0.0\n")],
        "bump dependency",
    );
    let dep_snap = repo_dep.snapshot();
    assert_ne!(
        &resolve_environment_spec(&dep_snap, SourceSide::Head, recipe, "orders-check", profile)
            .expect("dep spec")
            .environment_id(),
        base_id
    );

    let mut recipe_changed = recipe.clone();
    recipe_changed.services[0].readiness_timeout_seconds = 45;
    assert_ne!(
        &resolve_environment_spec(
            snap,
            SourceSide::Head,
            &recipe_changed,
            "orders-check",
            profile,
        )
        .expect("recipe spec")
        .environment_id(),
        base_id
    );
}
