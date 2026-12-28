//! Local content-addressed artifact directory. Bytes are immutable: a key is
//! the SHA-256 of the bytes, and every read verifies it.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use sqlx::Row;
use sych_core::{RunId, SCHEMA_VERSION, Sha256Digest, Timestamp, sha256};

use crate::{ArtifactKind, Partition, RunHandle, Storage, StorageError, int};

#[derive(Debug, Clone)]
pub struct ArtifactStore {
    root: PathBuf,
}

impl ArtifactStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `<partition hash>/<aa>/<hex>`; the partition keeps tenants and scopes apart on disk.
    pub fn key(partition: &Partition, digest: &Sha256Digest) -> String {
        let part =
            sha256(format!("{}\0{}", partition.tenant_id, partition.access_scope).as_bytes());
        let hex = digest.hex();
        format!("{}/{}/{hex}", &part.hex()[..32], &hex[..2])
    }

    fn path(&self, key: &str) -> PathBuf {
        self.root.join(key)
    }

    /// Writes and syncs the bytes before any pointer may reference them.
    pub fn put(&self, key: &str, bytes: &[u8]) -> Result<(), StorageError> {
        let path = self.path(key);
        if let Ok(existing) = fs::read(&path) {
            return if existing == bytes {
                Ok(())
            } else {
                Err(StorageError::Corrupt(format!(
                    "artifact {key} differs from its digest"
                )))
            };
        }

        let dir = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".tmp-{}", uuid::Uuid::now_v7()));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    /// Reads and verifies; a missing file is reported unavailable, never regenerated.
    pub fn get(&self, key: &str, digest: &Sha256Digest) -> Result<Vec<u8>, StorageError> {
        let bytes = match fs::read(self.path(key)) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Err(StorageError::ArtifactUnavailable(digest.clone()));
            }
            Err(err) => return Err(err.into()),
        };
        if &sha256(&bytes) == digest {
            Ok(bytes)
        } else {
            Err(StorageError::Corrupt(format!(
                "artifact {digest} fails its hash check"
            )))
        }
    }

    pub fn delete(&self, key: &str) -> Result<(), StorageError> {
        match fs::remove_file(self.path(key)) {
            Err(err) if err.kind() != ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the blob file is present on disk under `key`.
    pub fn exists(&self, key: &str) -> bool {
        self.path(key).is_file()
    }
}

/// Metadata for one artifact pinned to a run via `run_artifacts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArtifactEntry {
    pub role: String,
    pub sha256: Sha256Digest,
    pub size_bytes: u64,
    pub available: bool,
}

impl Storage {
    /// Stores raw immutable artifact bytes under `run`'s partition and pins them to `role`
    /// subject to `kind`'s retention window and the run's lease fence.
    pub async fn put_raw_artifact(
        &self,
        run: &RunHandle,
        role: &str,
        kind: ArtifactKind,
        bytes: &[u8],
        now: Timestamp,
    ) -> Result<Sha256Digest, StorageError> {
        let digest = sha256(bytes);
        let key = ArtifactStore::key(&run.partition, &digest);
        let p = &run.partition;
        let mut tx = self.write().await?;
        sqlx::query(
            "INSERT INTO artifacts (tenant_id, access_scope, sha256, kind, schema_version,
                 store_key, size, created_at, retain_until)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (tenant_id, access_scope, sha256)
             DO UPDATE SET retain_until = CASE
                 WHEN artifacts.retain_until > excluded.retain_until THEN artifacts.retain_until
                 ELSE excluded.retain_until END",
        )
        .bind(&p.tenant_id)
        .bind(&p.access_scope)
        .bind(digest.to_string())
        .bind(kind.as_str())
        .bind(i64::from(SCHEMA_VERSION))
        .bind(&key)
        .bind(int(bytes.len() as u64))
        .bind(now.as_second())
        .bind(now.as_second() + kind.retention_seconds())
        .execute(&mut *tx)
        .await?;
        // A retried server run pins again under its current fence; a stale one pins nothing.
        let fence = run.fence.as_ref();
        let pinned = sqlx::query(concat!(
            "INSERT INTO run_artifacts (run_id, role, tenant_id, access_scope, sha256)
             SELECT $1, $2, $3, $4, $5 WHERE CAST($6 AS BIGINT) IS NULL
                 OR EXISTS (SELECT 1 FROM runs WHERE runs.id = $7 AND runs.state IN ",
            active!(),
            " AND ",
            fenced!("$8", "$9", "$10", "$11"),
            ")
             ON CONFLICT (run_id, role) DO UPDATE SET sha256 = excluded.sha256"
        ))
        .bind(run.id.to_string())
        .bind(role)
        .bind(&p.tenant_id)
        .bind(&p.access_scope)
        .bind(digest.to_string())
        .bind(fence.map(|f| f.job_id))
        .bind(run.id.to_string())
        .bind(fence.map(|f| f.job_id))
        .bind(fence.map(|f| f.owner.clone()))
        .bind(fence.map(|f| f.epoch))
        .bind(now.as_second())
        .execute(&mut *tx)
        .await?;
        if pinned.rows_affected() != 1 {
            return Err(StorageError::Conflict(format!(
                "run {} is no longer worked under this lease",
                run.id
            )));
        }

        tx.commit().await?;
        self.store().put(&key, bytes)?;
        Ok(digest)
    }

    /// Reads raw artifact bytes pinned to a run under `role`, verifying its SHA-256 digest.
    /// Returns `Ok(None)` when the run has no artifact under `role`, and
    /// `Err(StorageError::ArtifactUnavailable)` once retention GC has removed it.
    pub async fn load_raw_artifact(
        &self,
        tenant_id: &str,
        run: RunId,
        role: &str,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let row = sqlx::query(
            "SELECT ra.sha256, a.store_key FROM runs r
             JOIN run_artifacts ra ON ra.run_id = r.id
             LEFT JOIN artifacts a ON a.tenant_id = ra.tenant_id
                 AND a.access_scope = ra.access_scope AND a.sha256 = ra.sha256
             WHERE r.id = $1 AND r.tenant_id = $2 AND ra.role = $3",
        )
        .bind(run.to_string())
        .bind(tenant_id)
        .bind(role)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let digest: String = row.get(0);
        let key: Option<String> = row.get(1);
        let digest: Sha256Digest = digest
            .parse()
            .map_err(|e: sych_core::FormatError| StorageError::Corrupt(e.to_string()))?;
        let key = key.ok_or_else(|| StorageError::ArtifactUnavailable(digest.clone()))?;
        let bytes = self.store().get(&key, &digest)?;
        Ok(Some(bytes))
    }

    /// Reads an optional JSON artifact pinned to `run` under `role`. Returns `Ok(None)` when
    /// no artifact was stored under `role` or when retention GC has already pruned its bytes.
    pub async fn load_optional_artifact<T: DeserializeOwned>(
        &self,
        tenant_id: &str,
        run: RunId,
        role: &str,
    ) -> Result<Option<T>, StorageError> {
        let row = sqlx::query(
            "SELECT ra.sha256, a.store_key FROM runs r
             JOIN run_artifacts ra ON ra.run_id = r.id
             LEFT JOIN artifacts a ON a.tenant_id = ra.tenant_id
                 AND a.access_scope = ra.access_scope AND a.sha256 = ra.sha256
             WHERE r.id = $1 AND r.tenant_id = $2 AND ra.role = $3",
        )
        .bind(run.to_string())
        .bind(tenant_id)
        .bind(role)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let digest: String = row.get(0);
        let key: Option<String> = row.get(1);
        match self.read_document(&digest, key) {
            Ok(doc) => Ok(Some(doc)),
            Err(StorageError::ArtifactUnavailable(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Lists artifacts pinned to `run` whose `role` starts with `prefix`, ordered by role.
    pub async fn list_run_artifacts_with_prefix(
        &self,
        tenant_id: &str,
        run: RunId,
        prefix: &str,
    ) -> Result<Vec<RunArtifactEntry>, StorageError> {
        let rows = sqlx::query(
            "SELECT ra.role, ra.sha256, a.store_key, a.size FROM runs r
             JOIN run_artifacts ra ON ra.run_id = r.id
             LEFT JOIN artifacts a ON a.tenant_id = ra.tenant_id
                 AND a.access_scope = ra.access_scope AND a.sha256 = ra.sha256
             WHERE r.id = $1 AND r.tenant_id = $2
                 AND substr(ra.role, 1, length($3)) = $4
             ORDER BY ra.role ASC",
        )
        .bind(run.to_string())
        .bind(tenant_id)
        .bind(prefix)
        .bind(prefix)
        .fetch_all(self.pool())
        .await?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let role: String = row.get(0);
            let digest: String = row.get(1);
            let key: Option<String> = row.get(2);
            let size: Option<i64> = row.get(3);
            let sha256: Sha256Digest = digest
                .parse()
                .map_err(|e: sych_core::FormatError| StorageError::Corrupt(e.to_string()))?;
            let available = key.as_deref().is_some_and(|k| self.store().exists(k));
            let size_bytes = size.and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
            entries.push(RunArtifactEntry {
                role,
                sha256,
                size_bytes,
                available,
            });
        }

        Ok(entries)
    }
}
