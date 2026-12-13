use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::Utc;
use dd_ftp_core::{
    ConnectionInfo, JobSite, TransferDirection, TransferJob, TransferStatus, COPIED_SOURCE_RETAINED,
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryPick {
    Last,
    One(Uuid),
    All,
}

#[derive(Debug)]
pub struct RetryPlan {
    pub recheck: Vec<TransferJob>,
    pub refused: Vec<JobSite>,
    /// Copy already committed. Delete the source and do not open the destination.
    pub cleanup: Vec<TransferJob>,
    /// Remote source on another site. Left failed. Nothing is transferred.
    pub cleanup_blocked: Vec<JobSite>,
}

fn empty_plan() -> RetryPlan {
    RetryPlan {
        recheck: Vec::new(),
        refused: Vec::new(),
        cleanup: Vec::new(),
        cleanup_blocked: Vec::new(),
    }
}

/// A local source can be removed on any connection. A remote source cannot.
fn can_delete_source(job: &TransferJob, active: Option<&ConnectionInfo>) -> bool {
    match job.direction {
        TransferDirection::Upload => true,
        TransferDirection::Download => active.is_some_and(|info| job.site.same_site(info)),
    }
}

#[derive(Debug, Default)]
pub struct TransferQueue {
    pub pending: Vec<TransferJob>,
    pub active: Vec<TransferJob>,
    pub completed: Vec<TransferJob>,
    pub failed: Vec<TransferJob>,
    pub cancelled: Vec<TransferJob>,
    last_progress: HashMap<Uuid, (Instant, u64)>,
    last_speed: HashMap<Uuid, f64>,
}

impl TransferQueue {
    pub fn enqueue(&mut self, mut job: TransferJob) {
        job.status = TransferStatus::Pending;
        self.pending.push(job);
    }

    pub fn start_next(&mut self) -> Option<TransferJob> {
        if self.pending.is_empty() {
            return None;
        }

        let mut job = self.pending.remove(0);
        job.status = TransferStatus::Active;
        self.active.push(job.clone());
        Some(job)
    }

    fn clear_progress(&mut self, id: Uuid) {
        self.last_progress.remove(&id);
        self.last_speed.remove(&id);
    }

    pub fn mark_completed(&mut self, mut job: TransferJob) {
        job.status = TransferStatus::Completed;
        self.active.retain(|j| j.id != job.id);
        self.clear_progress(job.id);
        self.completed.push(job);
    }

    pub fn mark_failed(&mut self, mut job: TransferJob) {
        job.status = TransferStatus::Failed;
        self.active.retain(|j| j.id != job.id);
        self.clear_progress(job.id);
        self.failed.push(job);
    }

    pub fn mark_cancelled(&mut self, mut job: TransferJob) {
        job.status = TransferStatus::Cancelled;
        self.active.retain(|j| j.id != job.id);
        self.clear_progress(job.id);
        self.cancelled.push(job);
    }

    pub fn retry_last_failed(&mut self) -> Option<TransferJob> {
        let mut job = self.failed.pop()?;
        job.retries = job.retries.saturating_add(1);
        job.status = TransferStatus::Pending;
        job.last_error = None;
        self.pending.push(job.clone());
        Some(job)
    }

    pub fn retry_failed(&mut self, id: Uuid) -> Option<TransferJob> {
        let idx = self.failed.iter().position(|j| j.id == id)?;
        let mut job = self.failed.remove(idx);
        job.retries = job.retries.saturating_add(1);
        job.status = TransferStatus::Pending;
        job.last_error = None;
        self.pending.push(job.clone());
        Some(job)
    }

    pub fn retry_all_failed(&mut self) -> usize {
        let jobs: Vec<TransferJob> = self.failed.drain(..).collect();
        let n = jobs.len();
        for mut job in jobs {
            job.retries = job.retries.saturating_add(1);
            job.status = TransferStatus::Pending;
            job.last_error = None;
            self.pending.push(job);
        }
        n
    }

    pub fn remove_pending(&mut self, id: Uuid) -> Option<TransferJob> {
        let idx = self.pending.iter().position(|j| j.id == id)?;
        Some(self.pending.remove(idx))
    }

    pub fn dismiss_failed(&mut self, id: Uuid) -> Option<TransferJob> {
        let idx = self.failed.iter().position(|j| j.id == id)?;
        Some(self.failed.remove(idx))
    }

    pub fn update_active_progress(&mut self, job_id: Uuid, transferred: u64, size: Option<u64>) {
        self.update_active_progress_at(job_id, transferred, size, Instant::now());
    }

    pub fn update_active_progress_at(
        &mut self,
        job_id: Uuid,
        transferred: u64,
        size: Option<u64>,
        now: Instant,
    ) {
        {
            let Some(job) = self.active.iter_mut().find(|j| j.id == job_id) else {
                return;
            };
            job.transferred_bytes = transferred;
            if size.is_some() {
                job.size_bytes = size;
            }
            job.updated_at = Utc::now();
        }
        if let Some((t0, bytes0)) = self.last_progress.get(&job_id).copied() {
            let dt = now.saturating_duration_since(t0);
            if dt >= Duration::from_millis(100) {
                let delta = transferred.saturating_sub(bytes0);
                let speed = delta as f64 / dt.as_secs_f64();
                self.last_speed.insert(job_id, speed);
                self.last_progress.insert(job_id, (now, transferred));
            }
        } else {
            self.last_progress.insert(job_id, (now, transferred));
        }
    }

    /// Bytes/sec and remaining time. ETA is `None` when size or speed is missing.
    pub fn speed_and_eta(&self, job_id: Uuid) -> Option<(f64, Option<Duration>)> {
        let speed = *self.last_speed.get(&job_id)?;
        let job = self.active.iter().find(|j| j.id == job_id)?;
        let eta = job.size_bytes.and_then(|size| {
            if speed > 0.0 {
                let remain = size.saturating_sub(job.transferred_bytes) as f64 / speed;
                Some(Duration::from_secs_f64(remain.max(0.0)))
            } else {
                None
            }
        });
        Some((speed, eta))
    }

    pub fn clear_pending(&mut self) -> usize {
        let count = self.pending.len();
        self.pending.clear();
        count
    }

    /// Pending jobs for another site become failed. Matching jobs stay in order.
    pub fn refuse_other_sites(&mut self, active: Option<&ConnectionInfo>) -> Vec<JobSite> {
        let pending = std::mem::take(&mut self.pending);
        let mut refused = Vec::new();
        for mut job in pending {
            if active.is_some_and(|info| job.site.same_site(info)) {
                self.pending.push(job);
            } else {
                let site = job.site.clone();
                job.status = TransferStatus::Failed;
                job.last_error = Some(format!("Reconnect to {}", site.reconnect_label()));
                job.updated_at = Utc::now();
                refused.push(site);
                self.failed.push(job);
            }
        }
        refused
    }

    /// Take failed jobs. A different site stays failed. A match is returned for a recheck.
    /// A retained source is returned for deletion only and stays failed until that delete works.
    pub fn plan_retry(&mut self, pick: RetryPick, active: Option<&ConnectionInfo>) -> RetryPlan {
        if let RetryPick::One(id) = pick {
            let Some(index) = self.failed.iter().position(|job| job.id == id) else {
                return empty_plan();
            };
            if self.failed[index].source_retained {
                let job = self.failed[index].clone();
                if can_delete_source(&job, active) {
                    let mut plan = empty_plan();
                    plan.cleanup.push(job);
                    return plan;
                }
                let site = job.site.clone();
                self.failed[index].last_error = Some(COPIED_SOURCE_RETAINED.to_string());
                self.failed[index].updated_at = Utc::now();
                let mut plan = empty_plan();
                plan.cleanup_blocked.push(site);
                return plan;
            }
            let mut job = self.failed.remove(index);
            if active.is_some_and(|info| job.site.same_site(info)) {
                job.retries = job.retries.saturating_add(1);
                job.last_error = None;
                job.status = TransferStatus::Pending;
                job.updated_at = Utc::now();
                let mut plan = empty_plan();
                plan.recheck.push(job);
                return plan;
            }
            let site = job.site.clone();
            job.status = TransferStatus::Failed;
            job.last_error = Some(format!("Reconnect to {}", site.reconnect_label()));
            job.updated_at = Utc::now();
            self.failed.insert(index, job);
            let mut plan = empty_plan();
            plan.refused.push(site);
            return plan;
        }
        let taken = match pick {
            RetryPick::Last => self.failed.pop().into_iter().collect(),
            RetryPick::One(_) => Vec::new(),
            RetryPick::All => std::mem::take(&mut self.failed),
        };
        let mut recheck = Vec::new();
        let mut refused = Vec::new();
        let mut cleanup = Vec::new();
        let mut cleanup_blocked = Vec::new();
        let mut put_back = Vec::new();
        for mut job in taken {
            if job.source_retained {
                if can_delete_source(&job, active) {
                    cleanup.push(job.clone());
                    put_back.push(job);
                } else {
                    let site = job.site.clone();
                    job.status = TransferStatus::Failed;
                    job.last_error = Some(COPIED_SOURCE_RETAINED.to_string());
                    job.updated_at = Utc::now();
                    cleanup_blocked.push(site);
                    put_back.push(job);
                }
                continue;
            }
            if active.is_some_and(|info| job.site.same_site(info)) {
                job.retries = job.retries.saturating_add(1);
                job.last_error = None;
                job.status = TransferStatus::Pending;
                job.updated_at = Utc::now();
                recheck.push(job);
            } else {
                let site = job.site.clone();
                job.status = TransferStatus::Failed;
                job.last_error = Some(format!("Reconnect to {}", site.reconnect_label()));
                job.updated_at = Utc::now();
                refused.push(site);
                put_back.push(job);
            }
        }
        self.failed.extend(put_back);
        RetryPlan {
            recheck,
            refused,
            cleanup,
            cleanup_blocked,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dd_ftp_core::{ConnectionInfo, Protocol, TransferDirection, TransferJob, TransferStatus};
    use uuid::Uuid;

    fn job(name: &str) -> TransferJob {
        TransferJob::new(
            format!("/tmp/{name}"),
            format!("/pub/{name}"),
            TransferDirection::Upload,
        )
    }

    #[test]
    fn enqueue_adds_pending() {
        let mut q = TransferQueue::default();
        q.enqueue(job("a"));
        q.enqueue(job("b"));
        assert_eq!(q.pending.len(), 2);
        assert_eq!(q.pending[0].status, TransferStatus::Pending);
        assert_eq!(q.pending[1].remote_path, "/pub/b");
    }

    #[test]
    fn start_next_is_fifo() {
        let mut q = TransferQueue::default();
        q.enqueue(job("first"));
        q.enqueue(job("second"));
        let a = q.start_next().expect("first");
        assert_eq!(a.remote_path, "/pub/first");
        assert_eq!(a.status, TransferStatus::Active);
        assert_eq!(q.pending.len(), 1);
        assert_eq!(q.active.len(), 1);
        let b = q.start_next().expect("second");
        assert_eq!(b.remote_path, "/pub/second");
        assert!(q.pending.is_empty());
        assert_eq!(q.active.len(), 2);
    }

    #[test]
    fn mark_completed_failed_cancelled() {
        let mut q = TransferQueue::default();
        q.enqueue(job("ok"));
        q.enqueue(job("fail"));
        q.enqueue(job("cancel"));
        let ok = q.start_next().unwrap();
        let fail = q.start_next().unwrap();
        let cancel = q.start_next().unwrap();
        q.mark_completed(ok);
        q.mark_failed(fail);
        q.mark_cancelled(cancel);
        assert!(q.active.is_empty());
        assert_eq!(q.completed.len(), 1);
        assert_eq!(q.completed[0].status, TransferStatus::Completed);
        assert_eq!(q.failed.len(), 1);
        assert_eq!(q.failed[0].status, TransferStatus::Failed);
        assert_eq!(q.cancelled.len(), 1);
        assert_eq!(q.cancelled[0].status, TransferStatus::Cancelled);
    }

    #[test]
    fn retry_last_failed_increments_retries() {
        let mut q = TransferQueue::default();
        let mut j = job("a");
        j.retries = 0;
        q.mark_failed(j);
        let retried = q.retry_last_failed().expect("retry");
        assert_eq!(retried.retries, 1);
        assert_eq!(retried.status, TransferStatus::Pending);
        assert_eq!(q.pending.len(), 1);
        assert!(q.failed.is_empty());
    }

    #[test]
    fn retry_failed_by_id_and_retry_all() {
        let mut q = TransferQueue::default();
        let a = job("a");
        let b = job("b");
        let a_id = a.id;
        q.mark_failed(a);
        q.mark_failed(b);
        assert_eq!(q.failed.len(), 2);
        let retried = q.retry_failed(a_id).expect("retry a");
        assert_eq!(retried.id, a_id);
        assert_eq!(retried.retries, 1);
        assert_eq!(q.pending.len(), 1);
        assert_eq!(q.failed.len(), 1);
        assert_eq!(q.retry_all_failed(), 1);
        assert_eq!(q.pending.len(), 2);
        assert!(q.failed.is_empty());
        assert_eq!(q.retry_all_failed(), 0);
    }

    #[test]
    fn remove_pending_and_dismiss_failed() {
        let mut q = TransferQueue::default();
        q.enqueue(job("keep"));
        q.enqueue(job("drop"));
        let drop_id = q.pending[1].id;
        assert!(q.remove_pending(drop_id).is_some());
        assert_eq!(q.pending.len(), 1);
        assert_eq!(q.pending[0].remote_path, "/pub/keep");
        let fail = job("fail");
        let fail_id = fail.id;
        q.mark_failed(fail);
        assert!(q.dismiss_failed(fail_id).is_some());
        assert!(q.failed.is_empty());
        assert!(q.remove_pending(Uuid::nil()).is_none());
    }

    #[test]
    fn clear_pending_returns_count() {
        let mut q = TransferQueue::default();
        q.enqueue(job("a"));
        q.enqueue(job("b"));
        q.enqueue(job("c"));
        assert_eq!(q.clear_pending(), 3);
        assert!(q.pending.is_empty());
        assert_eq!(q.clear_pending(), 0);
    }

    #[test]
    fn update_active_progress_ignores_unknown_ids() {
        let mut q = TransferQueue::default();
        q.enqueue(job("a"));
        let started = q.start_next().unwrap();
        q.update_active_progress(Uuid::nil(), 99, Some(100));
        assert_eq!(q.active[0].transferred_bytes, 0);
        q.update_active_progress(started.id, 10, Some(20));
        assert_eq!(q.active[0].transferred_bytes, 10);
        assert_eq!(q.active[0].size_bytes, Some(20));
    }

    #[test]
    fn cancel_does_not_drop_pending() {
        let mut q = TransferQueue::default();
        q.enqueue(job("active"));
        q.enqueue(job("keep"));
        let active = q.start_next().unwrap();
        assert_eq!(active.remote_path, "/pub/active");
        assert_eq!(q.pending.len(), 1);
        q.mark_cancelled(active);
        assert_eq!(q.pending.len(), 1);
        assert_eq!(q.pending[0].remote_path, "/pub/keep");
        assert_eq!(q.cancelled.len(), 1);
    }

    #[test]
    fn two_progress_samples_100ms_apart_yield_speed() {
        use std::time::Duration;
        let mut q = TransferQueue::default();
        q.enqueue(job("a"));
        let started = q.start_next().unwrap();
        let t0 = Instant::now();
        q.update_active_progress_at(started.id, 0, Some(10_000), t0);
        assert!(q.speed_and_eta(started.id).is_none());
        q.update_active_progress_at(
            started.id,
            1_000,
            Some(10_000),
            t0 + Duration::from_millis(100),
        );
        let (speed, eta) = q.speed_and_eta(started.id).expect("speed");
        assert!(speed > 0.0, "speed was {speed}");
        assert!(eta.is_some());
    }

    #[test]
    fn missing_size_eta_is_none() {
        use std::time::Duration;
        let mut q = TransferQueue::default();
        q.enqueue(job("a"));
        let started = q.start_next().unwrap();
        let t0 = Instant::now();
        q.update_active_progress_at(started.id, 0, None, t0);
        q.update_active_progress_at(started.id, 1_000, None, t0 + Duration::from_millis(150));
        let (speed, eta) = q.speed_and_eta(started.id).expect("speed");
        assert!(speed > 0.0);
        assert!(eta.is_none(), "missing size must not produce an ETA");
    }

    fn site(name: &str, host: &str) -> ConnectionInfo {
        ConnectionInfo {
            name: name.into(),
            host: host.into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        }
    }

    fn stamped(name: &str, info: &ConnectionInfo) -> TransferJob {
        let mut job = job(name);
        job.stamp_site(info);
        job.delete_source = true;
        job
    }

    #[test]
    fn plan_retry_keeps_a_different_site_and_rechecks_the_match() {
        let prod = site("prod", "a.example");
        let backup = site("backup", "b.example");
        let mut q = TransferQueue::default();
        let keep = stamped("keep", &prod);
        let other = stamped("other", &backup);
        let keep_id = keep.id;
        q.mark_failed(keep);
        q.mark_failed(other);
        let plan = q.plan_retry(RetryPick::All, Some(&prod));
        assert_eq!(plan.recheck.len(), 1);
        assert_eq!(plan.recheck[0].id, keep_id);
        assert_eq!(plan.recheck[0].retries, 1);
        assert!(plan.recheck[0].delete_source);
        assert!(plan.recheck[0].site.same_site(&prod));
        assert_eq!(plan.refused.len(), 1);
        assert_eq!(plan.refused[0].reconnect_label(), "backup");
        assert_eq!(q.failed.len(), 1);
        assert_eq!(
            q.failed[0].last_error.as_deref(),
            Some("Reconnect to backup")
        );
        assert!(!format!("{:?}", q.failed[0]).contains("s3cret-value"));
        assert!(q.pending.is_empty());
        assert!(plan.cleanup.is_empty());

        q.enqueue(stamped("run", &prod));
        q.enqueue(stamped("stop", &backup));
        let refused = q.refuse_other_sites(Some(&prod));
        assert_eq!(refused.len(), 1);
        assert_eq!(q.pending.len(), 1);
        assert!(q.pending[0].site.same_site(&prod));
        assert_eq!(q.failed.len(), 2);
    }

    #[test]
    fn retained_source_is_cleanup_not_a_rewrite() {
        use dd_ftp_core::TransferDirection;
        let prod = site("prod", "a.example");
        let backup = site("backup", "b.example");
        let mut kept = stamped("move.txt", &prod);
        kept.source_retained = true;
        kept.last_error = Some(COPIED_SOURCE_RETAINED.into());
        let mut remote = stamped("down.txt", &prod);
        remote.direction = TransferDirection::Download;
        remote.source_retained = true;
        remote.last_error = Some(COPIED_SOURCE_RETAINED.into());
        let mut q = TransferQueue::default();
        q.mark_failed(kept);
        q.mark_failed(remote.clone());

        let plan = q.plan_retry(RetryPick::All, Some(&prod));
        assert!(plan.recheck.is_empty());
        assert!(plan.refused.is_empty());
        assert_eq!(plan.cleanup.len(), 2);
        assert!(plan.cleanup.iter().all(|job| job.source_retained));
        assert!(q.pending.is_empty());
        assert_eq!(q.failed.len(), 2);
        assert!(q.failed.iter().all(|job| job.source_retained));

        let plan = q.plan_retry(RetryPick::Last, Some(&backup));
        assert!(plan.recheck.is_empty());
        assert!(
            plan.cleanup.is_empty(),
            "a remote source on another site is not deleted"
        );
        assert_eq!(plan.cleanup_blocked.len(), 1);
        assert!(q.pending.is_empty());
        assert_eq!(q.failed.len(), 2);
        assert_eq!(
            q.failed.last().unwrap().last_error.as_deref(),
            Some(COPIED_SOURCE_RETAINED)
        );
        assert!(!format!("{:?}", q.failed).contains("s3cret-value"));
    }
}
