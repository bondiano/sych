//! What `sych config learn` reads: the store's repositories and a repository's settled findings
//! that no rule covered.

use sqlx::Row;
use sych_core::learn::SettledFinding;

use crate::lineage::category;
use crate::{Storage, StorageError};

/// A repository bound in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundRepository {
    pub id: i64,
    pub tenant_id: String,
    pub full_name: String,
}

impl Storage {
    /// Every repository bound in the store, of every tenant.
    pub async fn bound_repositories(&self) -> Result<Vec<BoundRepository>, StorageError> {
        let rows = sqlx::query("SELECT id, tenant_id, full_name FROM repositories ORDER BY id")
            .fetch_all(self.pool())
            .await?;
        Ok(rows
            .iter()
            .map(|r| BoundRepository {
                id: r.get(0),
                tenant_id: r.get(1),
                full_name: r.get(2),
            })
            .collect())
    }

    /// Findings of `repository_id` without a rule, with a path and a title, that settled as
    /// `RESOLVED` or `DISMISSED` at `since` or later, in id order; a dismissed one carries its
    /// latest `FALSE_POSITIVE`/`WONT_FIX` rationale.
    pub async fn settled_unruled_findings(
        &self,
        repository_id: i64,
        since: i64,
    ) -> Result<Vec<SettledFinding>, StorageError> {
        let rows = sqlx::query(
            "SELECT f.id, f.change_id, f.category, f.path, f.title, f.state,
                    (SELECT fb.rationale FROM feedback fb
                     WHERE fb.finding_id = f.id
                       AND fb.judgement IN ('FALSE_POSITIVE', 'WONT_FIX')
                     ORDER BY fb.id DESC LIMIT 1)
             FROM findings f JOIN changes c ON c.id = f.change_id
             WHERE c.repository_id = $1 AND f.rule_id IS NULL AND f.updated_at >= $2
                 AND f.state IN ('RESOLVED', 'DISMISSED')
                 AND f.path IS NOT NULL AND f.title IS NOT NULL
             ORDER BY f.id",
        )
        .bind(repository_id)
        .bind(since)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| SettledFinding {
                id: r.get(0),
                change_id: r.get(1),
                category: category(&r.get::<String, _>(2)),
                path: r.get(3),
                title: r.get(4),
                state: r.get(5),
                rationale: r.get(6),
            })
            .collect())
    }
}
