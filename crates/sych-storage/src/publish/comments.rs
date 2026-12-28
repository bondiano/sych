//! Published comment lookup queries on `publication_objects` (`#364`).

use sqlx::Row;

use super::ObjectKind;
use crate::{Storage, StorageError};

/// Published comment reference belonging to one change in `publication_objects`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedCommentRef {
    pub kind: ObjectKind,
    pub fingerprint: Option<String>,
    pub remote_id: String,
}

impl Storage {
    /// Delivered inline and summary remote comment IDs belonging strictly to `change_id`,
    /// used to build trusted prior-suggestion comment references (`#364`).
    pub async fn published_comments_of_change(
        &self,
        change_id: i64,
    ) -> Result<Vec<PublishedCommentRef>, StorageError> {
        let rows = sqlx::query(
            "SELECT kind, fingerprint, remote_id
             FROM publication_objects
             WHERE change_id = $1 AND remote_id IS NOT NULL
             ORDER BY updated_at DESC, id DESC",
        )
        .bind(change_id)
        .fetch_all(self.pool())
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let kind = ObjectKind::stored(&row.get::<String, _>(0))?;
            let fingerprint: Option<String> = row.get(1);
            let remote_id: String = row.get(2);
            if !remote_id.trim().is_empty() {
                out.push(PublishedCommentRef {
                    kind,
                    fingerprint,
                    remote_id,
                });
            }
        }
        Ok(out)
    }
}
