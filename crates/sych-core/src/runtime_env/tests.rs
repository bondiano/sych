//! Unit tests for reproducible runtime environment recipes and [`EnvironmentId`] invalidation.

use std::collections::BTreeMap;

use super::*;
use crate::CiFormat;

fn sample_profile() -> ExecutionProfile {
    ExecutionProfile {
        image:
            "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000001"
                .into(),
        executable: "/usr/local/bin/check".into(),
        args: Vec::new(),
        timeout_seconds: 120,
        report: Some(CiFormat::RuntimeObservation),
        memory_mb: 1024,
        cpu_millis: 1000,
        pids: 256,
        compare_base: true,
        structured_observations: true,
        seed: Some("seed-a".into()),
        stability: None,
        expectations: Vec::new(),
        typed_checks: None,
        environment_recipe: Some("orders-db".into()),
        platform: Some("linux/amd64".into()),
    }
}

fn sample_recipe() -> EnvironmentRecipe {
    EnvironmentRecipe {
        schema_version: SchemaVersion,
        name: "orders-db".into(),
        profile_name: "orders-check".into(),
        platform: Some("linux/amd64".into()),
        dependency_inputs: vec!["Cargo.lock".parse().expect("path")],
        prepare_steps: vec![RecipeStep::SeedFixture {
            target: "fixtures/orders.sqlite".parse().expect("path"),
            schema_path: Some("fixtures/schema.sql".parse().expect("path")),
            seed_path: Some("fixtures/seed.sql".parse().expect("path")),
        }],
        services: vec![ServiceSpec {
            name: "orders-db".into(),
            kind: "sqlite".into(),
            readiness_probe: "sqlite_pragma_quick_check".into(),
            readiness_timeout_seconds: 15,
        }],
        seed: Some("fixture-v1".into()),
        template_ttl_seconds: 3600,
    }
}

#[test]
fn environment_id_invalidates_on_image_deps_seed_platform_or_recipe_change() {
    let profile = sample_profile();
    let recipe = sample_recipe();
    let deps = BTreeMap::from([("Cargo.lock".to_owned(), sha256(b"lock-v1"))]);
    let base_spec = EnvironmentSpec::from_recipe(&recipe, "orders-check", &profile, deps.clone());
    let base_id = base_spec.environment_id();
    assert_eq!(
        base_id,
        EnvironmentSpec::from_recipe(&recipe, "orders-check", &profile, deps.clone())
            .environment_id(),
        "identical inputs produce identical immutable EnvironmentId"
    );

    let mut changed_image = profile.clone();
    changed_image.image =
        "alpine:3.21@sha256:0000000000000000000000000000000000000000000000000000000000000002"
            .into();
    assert_ne!(
        base_id,
        EnvironmentSpec::from_recipe(&recipe, "orders-check", &changed_image, deps.clone())
            .environment_id()
    );

    let changed_deps = BTreeMap::from([("Cargo.lock".to_owned(), sha256(b"lock-v2"))]);
    assert_ne!(
        base_id,
        EnvironmentSpec::from_recipe(&recipe, "orders-check", &profile, changed_deps)
            .environment_id()
    );

    let mut changed_seed = recipe.clone();
    changed_seed.seed = Some("fixture-v2".into());
    assert_ne!(
        base_id,
        EnvironmentSpec::from_recipe(&changed_seed, "orders-check", &profile, deps.clone())
            .environment_id()
    );

    let mut changed_platform = profile.clone();
    changed_platform.platform = Some("linux/arm64".into());
    assert_ne!(
        base_id,
        EnvironmentSpec::from_recipe(&recipe, "orders-check", &changed_platform, deps.clone())
            .environment_id()
    );

    let mut changed_recipe = recipe.clone();
    changed_recipe.services[0].readiness_timeout_seconds = 45;
    assert_ne!(
        base_id,
        EnvironmentSpec::from_recipe(&changed_recipe, "orders-check", &profile, deps)
            .environment_id()
    );
}

#[test]
fn recipe_validation_rejects_unapproved_profiles_and_secret_paths() {
    let mut execution = Execution {
        enabled: true,
        allowed_profiles: vec!["orders-check".into()],
        profiles: BTreeMap::from([("orders-check".into(), sample_profile())]),
        ..Execution::default()
    };
    let recipe = sample_recipe();
    validate_recipe(&recipe, "orders-check", &execution).expect("valid recipe");

    let mut secret_recipe = recipe.clone();
    secret_recipe
        .dependency_inputs
        .push(".env".parse().expect("path"));
    assert!(matches!(
        validate_recipe(&secret_recipe, "orders-check", &execution),
        Err(RecipeValidationError::InvalidConfig { .. })
    ));

    execution.allowed_profiles.clear();
    assert!(matches!(
        validate_recipe(&recipe, "orders-check", &execution),
        Err(RecipeValidationError::ProfileNotApproved { .. })
    ));

    execution.enabled = false;
    assert_eq!(
        validate_recipe(&recipe, "orders-check", &execution),
        Err(RecipeValidationError::ExecutionDisabled)
    );
}

#[test]
fn recipe_path_rejects_traversal() {
    assert_eq!(
        recipe_path("orders-db").expect("safe path").as_str(),
        ".sych/environments/orders-db.yaml"
    );
    assert!(recipe_path("../escape").is_err());
    assert!(recipe_path("a/b").is_err());
    assert!(recipe_path("").is_err());
}
