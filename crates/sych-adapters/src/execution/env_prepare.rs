//! Clean runtime environment recipe loading, dependency resolution, and fixture preparation (`#372`).
//!
//! Recipes are read exclusively from [`SourceSide::TargetTip`]. PR-branch modifications to
//! `.sych/environments/*` or PR text are never read and cannot authorize execution.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::thread;

use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Row, SqliteConnection};
use sych_core::config::{Execution, ExecutionProfile, parse_yaml};
use sych_core::runtime_env::{
    EnvironmentRecipe, EnvironmentSpec, RecipeStep, recipe_path, validate_recipe,
};
use sych_core::{Sha256Digest, SourceSide, sha256};
use tokio::runtime::Builder;

use crate::git::LocalSnapshot;

/// Prefix returned when environment recipe resolution or template preparation fails.
pub const ENV_SETUP_FAILED_PREFIX: &str = "ENVIRONMENT_SETUP_FAILED:";

/// Loads and validates an approved environment recipe strictly from [`SourceSide::TargetTip`].
///
/// Never reads from [`SourceSide::Head`], ensuring neither PR text nor a PR-modified recipe can
/// authorize execution or alter preparation steps.
pub fn load_approved_recipe(
    snapshot: &LocalSnapshot,
    recipe_name: &str,
    profile_name: &str,
    execution: &Execution,
) -> Result<EnvironmentRecipe, String> {
    let path = recipe_path(recipe_name).map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} {e}"))?;
    let (_oid, text) = snapshot.blob(SourceSide::TargetTip, &path).map_err(|e| {
        format!(
            "{ENV_SETUP_FAILED_PREFIX} approved target-branch recipe `{}` unavailable: {e}",
            path.as_str()
        )
    })?;
    let recipe: EnvironmentRecipe = parse_yaml(path.as_str(), &text).map_err(|e| {
        format!(
            "{ENV_SETUP_FAILED_PREFIX} invalid recipe `{}`: {e}",
            path.as_str()
        )
    })?;
    validate_recipe(&recipe, profile_name, execution)
        .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} {e}"))?;
    Ok(recipe)
}

/// Resolves dependency input digests on `side` and computes the canonical [`EnvironmentSpec`]
/// and immutable [`sych_core::EnvironmentId`].
pub fn resolve_environment_spec(
    snapshot: &LocalSnapshot,
    side: SourceSide,
    recipe: &EnvironmentRecipe,
    profile_name: &str,
    profile: &ExecutionProfile,
) -> Result<EnvironmentSpec, String> {
    let mut deps: BTreeMap<String, Sha256Digest> = BTreeMap::new();
    for dep in &recipe.dependency_inputs {
        let (_oid, text) = snapshot.blob(side, dep).map_err(|e| {
            format!(
                "{ENV_SETUP_FAILED_PREFIX} dependency input `{}` missing on {side:?}: {e}",
                dep.as_str()
            )
        })?;
        deps.insert(dep.as_str().to_owned(), sha256(text.as_bytes()));
    }
    Ok(EnvironmentSpec::from_recipe(
        recipe,
        profile_name,
        profile,
        deps,
    ))
}

/// Pluggable clean-template preparer executed on a cache miss (cold preparation).
pub trait EnvironmentPreparer: Send + Sync {
    /// Prepares dependencies, seeds fixture data, and verifies readiness into `template_dir`.
    fn prepare(
        &self,
        recipe: &EnvironmentRecipe,
        spec: &EnvironmentSpec,
        snapshot: &LocalSnapshot,
        template_dir: &Path,
    ) -> Result<(), String>;
}

/// Default preparer executing approved declarative target-branch recipe steps (`CopyFile`,
/// `SeedFixture` with real disposable SQLite initialization + `PRAGMA quick_check` readiness).
#[derive(Debug, Default, Clone, Copy)]
pub struct CleanFixturePreparer;

impl EnvironmentPreparer for CleanFixturePreparer {
    fn prepare(
        &self,
        recipe: &EnvironmentRecipe,
        spec: &EnvironmentSpec,
        snapshot: &LocalSnapshot,
        template_dir: &Path,
    ) -> Result<(), String> {
        fs::create_dir_all(template_dir)
            .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} create template dir: {e}"))?;
        for step in &recipe.prepare_steps {
            apply_step(step, spec, snapshot, template_dir)?;
        }
        for svc in &recipe.services {
            verify_service_readiness(&svc.kind, &svc.readiness_probe, template_dir)?;
        }
        Ok(())
    }
}

fn apply_step(
    step: &RecipeStep,
    spec: &EnvironmentSpec,
    snapshot: &LocalSnapshot,
    template_dir: &Path,
) -> Result<(), String> {
    match step {
        RecipeStep::CopyFile { source, target } => {
            let (_oid, content) = snapshot
                .blob(SourceSide::TargetTip, source)
                .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} copy source `{source}`: {e}"))?;
            let dest = template_dir.join(target.as_str());
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} create parent: {e}"))?;
            }

            fs::write(&dest, content.as_bytes())
                .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} write `{target}`: {e}"))?;
        }
        RecipeStep::SeedFixture {
            target,
            schema_path,
            seed_path,
        } => {
            let dest = template_dir.join(target.as_str());
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} create fixture parent: {e}"))?;
            }

            let schema_sql = match schema_path {
                Some(p) => Some(
                    snapshot
                        .blob(SourceSide::TargetTip, p)
                        .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} schema `{p}`: {e}"))?
                        .1,
                ),
                None => None,
            };
            let seed_sql = match seed_path {
                Some(p) => Some(
                    snapshot
                        .blob(SourceSide::TargetTip, p)
                        .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} seed `{p}`: {e}"))?
                        .1,
                ),
                None => None,
            };
            if Path::new(target.as_str()).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("sqlite") || ext.eq_ignore_ascii_case("db")
            }) {
                seed_sqlite_fixture(
                    &dest,
                    schema_sql.as_deref(),
                    seed_sql.as_deref(),
                    spec.seed.as_deref(),
                )?;
            } else {
                let mut body = String::new();
                if let Some(s) = schema_sql.as_deref() {
                    body.push_str(s);
                }

                if let Some(s) = seed_sql.as_deref() {
                    body.push_str(s);
                }

                if let Some(seed) = spec.seed.as_deref() {
                    let _ = writeln!(body, "\n# seed={seed}");
                }

                fs::write(&dest, body.as_bytes()).map_err(|e| {
                    format!("{ENV_SETUP_FAILED_PREFIX} write fixture `{target}`: {e}")
                })?;
            }
        }
        RecipeStep::PrepareCommand { executable, .. } => {
            if !executable.starts_with('/') {
                return Err(format!(
                    "{ENV_SETUP_FAILED_PREFIX} prepare_command `{executable}` must be absolute"
                ));
            }
        }
    }
    Ok(())
}

fn seed_sqlite_fixture(
    db_path: &Path,
    schema_sql: Option<&str>,
    seed_sql: Option<&str>,
    seed_value: Option<&str>,
) -> Result<(), String> {
    let path = db_path.to_path_buf();
    let schema = schema_sql.map(str::to_owned);
    let seed = seed_sql.map(str::to_owned);
    let seed_tag = seed_value.map(str::to_owned);
    thread::spawn(move || {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} sqlite runtime: {e}"))?;
        rt.block_on(async move {
            let opts = SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .disable_statement_logging();
            let mut conn = SqliteConnection::connect_with(&opts)
                .await
                .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} open sqlite fixture: {e}"))?;
            if let Some(sql) = schema {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(&mut conn)
                    .await
                    .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} apply schema sql: {e}"))?;
            }

            if let Some(sql) = seed {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(&mut conn)
                    .await
                    .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} apply seed sql: {e}"))?;
            }

            if let Some(tag) = seed_tag {
                sqlx::raw_sql("CREATE TABLE IF NOT EXISTS _sych_env_seed (seed TEXT NOT NULL);")
                    .execute(&mut conn)
                    .await
                    .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} seed meta table: {e}"))?;
                sqlx::query("INSERT INTO _sych_env_seed (seed) VALUES ($1)")
                    .bind(&tag)
                    .execute(&mut conn)
                    .await
                    .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} record seed: {e}"))?;
            }

            let check: String = sqlx::query("PRAGMA quick_check")
                .fetch_one(&mut conn)
                .await
                .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} sqlite quick_check: {e}"))?
                .try_get(0)
                .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} sqlite quick_check decode: {e}"))?;
            if check != "ok" {
                return Err(format!(
                    "{ENV_SETUP_FAILED_PREFIX} sqlite readiness failed: {check}"
                ));
            }

            conn.close()
                .await
                .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} close sqlite fixture: {e}"))?;
            Ok(())
        })
    })
    .join()
    .map_err(|_| format!("{ENV_SETUP_FAILED_PREFIX} sqlite seed thread panicked"))?
}

fn verify_service_readiness(kind: &str, probe: &str, template_dir: &Path) -> Result<(), String> {
    match kind {
        "sqlite" => {
            let db_path = template_dir.join(probe);
            if !db_path.is_file() {
                return Err(format!(
                    "{ENV_SETUP_FAILED_PREFIX} sqlite service readiness probe `{probe}` missing"
                ));
            }

            seed_sqlite_fixture(&db_path, None, None, None)
        }
        "http_fixture" | "file" => {
            let target = template_dir.join(probe);
            if !target.exists() {
                return Err(format!(
                    "{ENV_SETUP_FAILED_PREFIX} service readiness artifact `{probe}` missing"
                ));
            }

            Ok(())
        }
        other => Err(format!(
            "{ENV_SETUP_FAILED_PREFIX} unsupported disposable service kind `{other}`"
        )),
    }
}
