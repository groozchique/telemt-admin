use crate::db::{Db, current_unix_timestamp};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkBroadcastSummary {
    pub id: i64,
    pub created_by: i64,
    pub status: String,
    pub total: i64,
    pub pending: i64,
    pub processing: i64,
    pub sent: i64,
    pub skipped: i64,
    pub failed: i64,
}

impl LinkBroadcastSummary {
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "running")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateLinkBroadcastResult {
    Created { job_id: i64, recipient_count: i64 },
    AlreadyActive { job_id: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkBroadcastRecipient {
    pub id: i64,
    pub tg_user_id: i64,
}

impl Db {
    pub async fn approved_user_count(&self) -> Result<i64, anyhow::Error> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM registration_requests WHERE status = 'approved'",
        )
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn create_link_broadcast(
        &self,
        created_by: i64,
    ) -> Result<CreateLinkBroadcastResult, anyhow::Error> {
        let now = current_unix_timestamp()?;
        let mut tx = self.pool.begin().await?;

        if let Some(job_id) = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM link_broadcast_jobs
             WHERE status IN ('pending', 'running')
             ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?
        {
            return Ok(CreateLinkBroadcastResult::AlreadyActive { job_id });
        }

        let result = sqlx::query(
            "INSERT INTO link_broadcast_jobs (created_by, status, created_at)
             VALUES (?, 'pending', ?)",
        )
        .bind(created_by)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let job_id = result.last_insert_rowid();

        let recipients = sqlx::query(
            "INSERT INTO link_broadcast_recipients (job_id, tg_user_id, state)
             SELECT ?, tg_user_id, 'pending'
             FROM registration_requests
             WHERE status = 'approved'",
        )
        .bind(job_id)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;

        tx.commit().await?;
        Ok(CreateLinkBroadcastResult::Created {
            job_id,
            recipient_count: recipients,
        })
    }

    pub async fn recover_link_broadcasts(&self) -> Result<Vec<i64>, anyhow::Error> {
        sqlx::query(
            "UPDATE link_broadcast_recipients
             SET state = 'pending'
             WHERE state = 'processing'
               AND job_id IN (
                   SELECT id FROM link_broadcast_jobs
                   WHERE status IN ('pending', 'running')
               )",
        )
        .execute(&self.pool)
        .await?;

        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT id FROM link_broadcast_jobs
             WHERE status IN ('pending', 'running')
             ORDER BY id ASC",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn activate_link_broadcast(&self, job_id: i64) -> Result<bool, anyhow::Error> {
        let now = current_unix_timestamp()?;
        Ok(sqlx::query(
            "UPDATE link_broadcast_jobs
             SET status = 'running', started_at = COALESCE(started_at, ?)
             WHERE id = ? AND status IN ('pending', 'running')",
        )
        .bind(now)
        .bind(job_id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn is_link_broadcast_running(&self, job_id: i64) -> Result<bool, anyhow::Error> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM link_broadcast_jobs WHERE id = ? AND status = 'running'",
        )
        .bind(job_id)
        .fetch_one(&self.pool)
        .await?
            > 0)
    }

    pub async fn claim_next_link_broadcast_recipient(
        &self,
        job_id: i64,
    ) -> Result<Option<LinkBroadcastRecipient>, anyhow::Error> {
        let mut tx = self.pool.begin().await?;
        let recipient = sqlx::query_as::<_, (i64, i64)>(
            "SELECT r.id, r.tg_user_id
             FROM link_broadcast_recipients r
             JOIN link_broadcast_jobs j ON j.id = r.job_id
             WHERE r.job_id = ? AND j.status = 'running' AND r.state = 'pending'
             ORDER BY r.id ASC
             LIMIT 1",
        )
        .bind(job_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some((id, tg_user_id)) = recipient else {
            tx.commit().await?;
            return Ok(None);
        };

        let updated = sqlx::query(
            "UPDATE link_broadcast_recipients
             SET state = 'processing', attempts = attempts + 1, last_error = NULL
             WHERE id = ? AND state = 'pending'",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;

        if updated == 0 {
            return Ok(None);
        }
        Ok(Some(LinkBroadcastRecipient { id, tg_user_id }))
    }

    pub async fn complete_link_broadcast_recipient(
        &self,
        recipient_id: i64,
        state: &str,
        last_error: Option<&str>,
    ) -> Result<(), anyhow::Error> {
        let sent_at = (state == "sent").then(current_unix_timestamp).transpose()?;
        sqlx::query(
            "UPDATE link_broadcast_recipients
             SET state = ?, last_error = ?, sent_at = ?
             WHERE id = ? AND state = 'processing'",
        )
        .bind(state)
        .bind(last_error)
        .bind(sent_at)
        .bind(recipient_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_link_broadcast_if_done(&self, job_id: i64) -> Result<bool, anyhow::Error> {
        let now = current_unix_timestamp()?;
        Ok(sqlx::query(
            "UPDATE link_broadcast_jobs
             SET status = 'completed', finished_at = ?
             WHERE id = ?
               AND status = 'running'
               AND NOT EXISTS (
                   SELECT 1 FROM link_broadcast_recipients
                   WHERE job_id = ? AND state IN ('pending', 'processing')
               )",
        )
        .bind(now)
        .bind(job_id)
        .bind(job_id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn stop_link_broadcast(&self, job_id: i64) -> Result<bool, anyhow::Error> {
        let now = current_unix_timestamp()?;
        let mut tx = self.pool.begin().await?;
        let stopped = sqlx::query(
            "UPDATE link_broadcast_jobs
             SET status = 'stopped', finished_at = ?
             WHERE id = ? AND status IN ('pending', 'running')",
        )
        .bind(now)
        .bind(job_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        if stopped {
            sqlx::query(
                "UPDATE link_broadcast_recipients
                 SET state = 'skipped', last_error = 'stopped by administrator'
                 WHERE job_id = ? AND state = 'pending'",
            )
            .bind(job_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(stopped)
    }

    pub async fn active_link_broadcast(
        &self,
    ) -> Result<Option<LinkBroadcastSummary>, anyhow::Error> {
        self.link_broadcast_summary_where("j.status IN ('pending', 'running')", &[])
            .await
    }

    pub async fn link_broadcast_summary(
        &self,
        job_id: i64,
    ) -> Result<Option<LinkBroadcastSummary>, anyhow::Error> {
        self.link_broadcast_summary_where("j.id = ?", &[job_id])
            .await
    }

    async fn link_broadcast_summary_where(
        &self,
        predicate: &str,
        binds: &[i64],
    ) -> Result<Option<LinkBroadcastSummary>, anyhow::Error> {
        let sql = format!(
            "SELECT j.id, j.created_by, j.status,
                    COUNT(r.id),
                    COALESCE(SUM(r.state = 'pending'), 0),
                    COALESCE(SUM(r.state = 'processing'), 0),
                    COALESCE(SUM(r.state = 'sent'), 0),
                    COALESCE(SUM(r.state = 'skipped'), 0),
                    COALESCE(SUM(r.state = 'failed'), 0)
             FROM link_broadcast_jobs j
             LEFT JOIN link_broadcast_recipients r ON r.job_id = j.id
             WHERE {predicate}
             GROUP BY j.id
             ORDER BY j.id DESC
             LIMIT 1"
        );
        let mut query = sqlx::query_as::<_, (i64, i64, String, i64, i64, i64, i64, i64, i64)>(&sql);
        for bind in binds {
            query = query.bind(bind);
        }
        Ok(query.fetch_optional(&self.pool).await?.map(
            |(id, created_by, status, total, pending, processing, sent, skipped, failed)| {
                LinkBroadcastSummary {
                    id,
                    created_by,
                    status,
                    total,
                    pending,
                    processing,
                    sent,
                    skipped,
                    failed,
                }
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{CreateLinkBroadcastResult, LinkBroadcastSummary};
    use crate::db::test_support::TestDb;
    use crate::db::{STATUS_APPROVED, STATUS_PENDING, is_unique_violation};

    async fn add_user(
        db: &crate::db::Db,
        tg_user_id: i64,
        status: &str,
    ) -> Result<(), anyhow::Error> {
        sqlx::query(
            "INSERT INTO registration_requests (tg_user_id, status, created_at)
             VALUES (?, ?, 1)",
        )
        .bind(tg_user_id)
        .bind(status)
        .execute(&db.pool)
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn link_broadcast_snapshots_only_approved_users() -> Result<(), anyhow::Error> {
        let fixture = TestDb::new().await?;
        add_user(&fixture.db, 1, STATUS_APPROVED).await?;
        add_user(&fixture.db, 2, STATUS_PENDING).await?;
        add_user(&fixture.db, 3, STATUS_APPROVED).await?;

        let created = fixture.db.create_link_broadcast(99).await?;
        let CreateLinkBroadcastResult::Created {
            job_id,
            recipient_count,
        } = created
        else {
            panic!("рассылка не должна быть активна");
        };
        assert_eq!(recipient_count, 2);

        let summary = fixture
            .db
            .link_broadcast_summary(job_id)
            .await?
            .expect("summary should exist");
        assert_eq!(summary.total, 2);
        assert_eq!(summary.pending, 2);
        assert!(summary.is_active());
        Ok(())
    }

    #[tokio::test]
    async fn link_broadcast_allows_only_one_active_job() -> Result<(), anyhow::Error> {
        let fixture = TestDb::new().await?;
        let CreateLinkBroadcastResult::Created { job_id, .. } =
            fixture.db.create_link_broadcast(99).await?
        else {
            panic!("первая рассылка должна быть создана");
        };
        assert_eq!(
            fixture.db.create_link_broadcast(100).await?,
            CreateLinkBroadcastResult::AlreadyActive { job_id }
        );
        Ok(())
    }

    #[tokio::test]
    async fn partial_unique_index_prevents_coexisting_pending_and_running_jobs()
    -> Result<(), anyhow::Error> {
        let fixture = TestDb::new().await?;
        let CreateLinkBroadcastResult::Created { job_id, .. } =
            fixture.db.create_link_broadcast(99).await?
        else {
            panic!("первая рассылка должна быть создана");
        };
        assert!(fixture.db.activate_link_broadcast(job_id).await?);

        let insert_err = sqlx::query(
            "INSERT INTO link_broadcast_jobs (created_by, status, created_at)
             VALUES (?, 'pending', 2)",
        )
        .bind(100_i64)
        .execute(&fixture.db.pool)
        .await
        .expect_err("partial unique index must reject pending job while running job exists");
        assert!(is_unique_violation(&insert_err));
        Ok(())
    }

    #[tokio::test]
    async fn recover_link_broadcasts_resets_processing_recipients_to_pending()
    -> Result<(), anyhow::Error> {
        let fixture = TestDb::new().await?;
        add_user(&fixture.db, 1, STATUS_APPROVED).await?;
        add_user(&fixture.db, 2, STATUS_APPROVED).await?;

        let CreateLinkBroadcastResult::Created { job_id, .. } =
            fixture.db.create_link_broadcast(99).await?
        else {
            panic!("рассылка должна быть создана");
        };
        assert!(fixture.db.activate_link_broadcast(job_id).await?);
        let claimed = fixture
            .db
            .claim_next_link_broadcast_recipient(job_id)
            .await?
            .expect("first recipient should be claimed");
        assert_eq!(claimed.tg_user_id, 1);

        let before = fixture
            .db
            .link_broadcast_summary(job_id)
            .await?
            .expect("summary should exist");
        assert_eq!(before.processing, 1);
        assert_eq!(before.pending, 1);

        let recovered_jobs = fixture.db.recover_link_broadcasts().await?;
        assert_eq!(recovered_jobs, vec![job_id]);

        let after = fixture
            .db
            .link_broadcast_summary(job_id)
            .await?
            .expect("summary should exist");
        assert_eq!(after.processing, 0);
        assert_eq!(after.pending, 2);
        Ok(())
    }

    #[tokio::test]
    async fn finish_link_broadcast_if_done_waits_for_all_recipients() -> Result<(), anyhow::Error> {
        let fixture = TestDb::new().await?;
        add_user(&fixture.db, 1, STATUS_APPROVED).await?;
        add_user(&fixture.db, 2, STATUS_APPROVED).await?;

        let CreateLinkBroadcastResult::Created { job_id, .. } =
            fixture.db.create_link_broadcast(99).await?
        else {
            panic!("рассылка должна быть создана");
        };
        assert!(fixture.db.activate_link_broadcast(job_id).await?);
        assert!(!fixture.db.finish_link_broadcast_if_done(job_id).await?);

        let first = fixture
            .db
            .claim_next_link_broadcast_recipient(job_id)
            .await?
            .expect("first recipient");
        assert!(!fixture.db.finish_link_broadcast_if_done(job_id).await?);
        fixture
            .db
            .complete_link_broadcast_recipient(first.id, "sent", None)
            .await?;
        assert!(!fixture.db.finish_link_broadcast_if_done(job_id).await?);

        let second = fixture
            .db
            .claim_next_link_broadcast_recipient(job_id)
            .await?
            .expect("second recipient");
        fixture
            .db
            .complete_link_broadcast_recipient(second.id, "failed", Some("blocked"))
            .await?;

        assert!(fixture.db.finish_link_broadcast_if_done(job_id).await?);
        assert!(!fixture.db.finish_link_broadcast_if_done(job_id).await?);

        let summary = fixture
            .db
            .link_broadcast_summary(job_id)
            .await?
            .expect("summary should exist");
        assert_eq!(summary.status, "completed");
        assert!(!summary.is_active());
        assert_eq!(summary.sent, 1);
        assert_eq!(summary.failed, 1);
        Ok(())
    }

    #[tokio::test]
    async fn stopping_link_broadcast_skips_remaining_recipients() -> Result<(), anyhow::Error> {
        let fixture = TestDb::new().await?;
        add_user(&fixture.db, 1, STATUS_APPROVED).await?;
        let CreateLinkBroadcastResult::Created { job_id, .. } =
            fixture.db.create_link_broadcast(99).await?
        else {
            panic!("рассылка должна быть создана");
        };
        assert!(fixture.db.activate_link_broadcast(job_id).await?);
        assert!(fixture.db.stop_link_broadcast(job_id).await?);
        let LinkBroadcastSummary {
            status, skipped, ..
        } = fixture
            .db
            .link_broadcast_summary(job_id)
            .await?
            .expect("summary should exist");
        assert_eq!(status, "stopped");
        assert_eq!(skipped, 1);
        Ok(())
    }
}
