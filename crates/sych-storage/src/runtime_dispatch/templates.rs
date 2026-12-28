//! Scoped clean runtime environment template metadata, warm-reuse tracking, and expiry.

use sqlx::Row;
use sqlx::any::AnyRow;
use sych_core::runtime_env::{EnvironmentTemplateRecord, TemplateState};
use sych_core::{EnvironmentId, SchemaVersion, Timestamp};

use crate::{Storage, StorageError};

use super::UpsertTemplate;

fn decode_template(row: &AnyRow) -> Result<EnvironmentTemplateRecord, StorageError> {
    let env_raw: String = row.get(2);
    let state_raw: String = row.get(8);
    let environment_id: EnvironmentId = env_raw
        .parse()
        .map_err(|_| StorageError::Corrupt(format!("environment id `{env_raw}`")))?;
    let state = TemplateState::parse_stored(&state_raw)
        .ok_or_else(|| StorageError::Corrupt(format!("template state `{state_raw}`")))?;
    Ok(EnvironmentTemplateRecord {
        schema_version: SchemaVersion,
        environment_id,
        tenant_id: row.get(0),
        access_scope: row.get(1),
        profile_name: row.get(3),
        recipe_name: row.get(4),
        platform: row.get(5),
        image: row.get(6),
        seed: row.get(7),
        state,
        reuse_count: u64::try_from(row.get::<i64, _>(9)).unwrap_or(0),
        prep_duration_ms: u64::try_from(row.get::<i64, _>(10)).unwrap_or(0),
        created_at: row.get(11),
        last_used_at: row.get(12),
        expires_at: row.get(13),
    })
}

macro_rules! template_select {
    ($where:literal) => {
        concat!(
            "SELECT tenant_id, access_scope, environment_id, profile_name,
                recipe_name, platform, image, seed, state, reuse_count, prep_duration_ms,
                created_at, last_used_at, expires_at
             FROM runtime_environment_templates ",
            $where
        )
    };
}

impl Storage {
    /// Records a cold-prepared clean template or increments `reuse_count` when a matching
    /// `READY` template already exists for `(tenant_id, access_scope, environment_id)`.
    pub async fn upsert_environment_template(
        &self,
        tpl: &UpsertTemplate<'_>,
        now: Timestamp,
    ) -> Result<EnvironmentTemplateRecord, StorageError> {
        let at = now.as_second();
        let expires_at = at + i64::from(tpl.ttl_seconds);
        let prep_ms = i64::try_from(tpl.prep_duration_ms).unwrap_or(i64::MAX);
        let mut tx = self.write().await?;
        sqlx::query(
            "INSERT INTO runtime_environment_templates (
                 tenant_id, access_scope, environment_id, profile_name, recipe_name,
                 platform, image, seed, state, reuse_count, prep_duration_ms,
                 created_at, last_used_at, expires_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'READY', 0, $9, $10, $11, $12)
             ON CONFLICT (tenant_id, access_scope, environment_id) DO UPDATE SET
                 state = 'READY',
                 reuse_count = CASE
                     WHEN runtime_environment_templates.state = 'READY'
                          AND runtime_environment_templates.expires_at > $10
                     THEN runtime_environment_templates.reuse_count + 1
                     ELSE 0
                 END,
                 prep_duration_ms = CASE
                     WHEN runtime_environment_templates.state = 'READY'
                          AND runtime_environment_templates.expires_at > $10
                     THEN runtime_environment_templates.prep_duration_ms
                     ELSE excluded.prep_duration_ms
                 END,
                 last_used_at = excluded.last_used_at,
                 expires_at = excluded.expires_at",
        )
        .bind(tpl.tenant_id)
        .bind(tpl.access_scope)
        .bind(tpl.environment_id.to_string())
        .bind(tpl.profile_name)
        .bind(tpl.recipe_name)
        .bind(tpl.platform)
        .bind(tpl.image)
        .bind(tpl.seed)
        .bind(prep_ms)
        .bind(at)
        .bind(at)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;

        let row = sqlx::query(template_select!(
            "WHERE tenant_id = $1 AND access_scope = $2 AND environment_id = $3"
        ))
        .bind(tpl.tenant_id)
        .bind(tpl.access_scope)
        .bind(tpl.environment_id.to_string())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        decode_template(&row)
    }

    /// Reads one scoped environment template within `(tenant_id, access_scope)`.
    pub async fn get_environment_template(
        &self,
        tenant_id: &str,
        access_scope: &str,
        environment_id: &EnvironmentId,
    ) -> Result<Option<EnvironmentTemplateRecord>, StorageError> {
        let row = sqlx::query(template_select!(
            "WHERE tenant_id = $1 AND access_scope = $2 AND environment_id = $3"
        ))
        .bind(tenant_id)
        .bind(access_scope)
        .bind(environment_id.to_string())
        .fetch_optional(self.pool())
        .await?;
        row.as_ref().map(decode_template).transpose()
    }

    /// Lists cached clean environment templates of `tenant_id`, most recently used first.
    pub async fn list_environment_templates(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<EnvironmentTemplateRecord>, StorageError> {
        let rows = sqlx::query(template_select!(
            "WHERE tenant_id = $1 ORDER BY last_used_at DESC, environment_id ASC"
        ))
        .bind(tenant_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(decode_template).collect()
    }

    /// Marks a scoped template `INVALIDATED` so the next run prepares a fresh one.
    pub async fn invalidate_environment_template(
        &self,
        tenant_id: &str,
        access_scope: &str,
        environment_id: &EnvironmentId,
    ) -> Result<bool, StorageError> {
        let mut tx = self.write().await?;
        let done = sqlx::query(
            "UPDATE runtime_environment_templates SET state = 'INVALIDATED'
             WHERE tenant_id = $1 AND access_scope = $2 AND environment_id = $3
               AND state = 'READY'",
        )
        .bind(tenant_id)
        .bind(access_scope)
        .bind(environment_id.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }
}
