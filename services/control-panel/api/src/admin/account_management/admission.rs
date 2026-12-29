//! Bounded admission for provider candidate verification.
use super::{ApiError, StatusCode, Value, VerificationFailure, provider_verify};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
type Attempts = HashMap<String, VecDeque<Instant>>;
#[derive(Clone)]
pub(in crate::admin) struct CandidateVerificationAdmission {
    slots: Arc<Semaphore>,
    attempts: Arc<Mutex<Attempts>>,
}

impl Default for CandidateVerificationAdmission {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(4)),
            attempts: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl CandidateVerificationAdmission {
    pub(super) async fn admit(&self, subject: &str) -> Result<(), ApiError> {
        let now = Instant::now();
        let mut map = self.attempts.lock().await;
        map.retain(|_, v| {
            v.back()
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
        });
        Self::record_attempt(&mut map, subject, now)
    }

    fn record_attempt(map: &mut Attempts, subject: &str, now: Instant) -> Result<(), ApiError> {
        if map.len() >= 4096 && !map.contains_key(subject) {
            return Err(Self::rate_limit());
        }
        let bucket = map.entry(subject.to_owned()).or_default();
        while bucket
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            bucket.pop_front();
        }
        if bucket.len() >= 20 {
            return Err(Self::rate_limit());
        }
        bucket.push_back(now);
        Ok(())
    }

    fn rate_limit() -> ApiError {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "candidate verification rate limit exceeded".into(),
        )
    }

    pub(super) async fn verify(
        &self,
        account: &crate::accounts::ResolvedAccount,
    ) -> Result<Value, VerificationFailure> {
        tokio::time::timeout(Duration::from_secs(20), self.verify_admitted(account))
            .await
            .map_err(|_| {
                provider_verify::VerifyError::from(provider_verify::VerifyErrorKind::Timeout)
            })?
    }

    async fn verify_admitted(
        &self,
        account: &crate::accounts::ResolvedAccount,
    ) -> Result<Value, VerificationFailure> {
        let _slot = self
            .slots
            .acquire()
            .await
            .map_err(|_| ApiError::unavailable())?;
        let verified = provider_verify::verify(account).await?;
        if verified["ok"] != true {
            return Err(provider_verify::VerifyError::from(
                provider_verify::VerifyErrorKind::InvalidResponse,
            )
            .into());
        }
        Ok(verified)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_admission_bounds_and_rolling_window_do_not_reuse_stale_counts() {
        let mut attempts = HashMap::new();
        let now = Instant::now();
        for _ in 0..20 {
            CandidateVerificationAdmission::record_attempt(&mut attempts, "alice", now).unwrap();
        }
        let denied = CandidateVerificationAdmission::record_attempt(&mut attempts, "alice", now)
            .unwrap_err();
        assert_eq!(denied.0, StatusCode::TOO_MANY_REQUESTS);
        CandidateVerificationAdmission::record_attempt(
            &mut attempts,
            "alice",
            now + Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(attempts["alice"].len(), 1);
    }

    #[test]
    fn candidate_admission_rejects_unbounded_unique_subjects() {
        let mut attempts = HashMap::new();
        let now = Instant::now();
        for index in 0..4096 {
            CandidateVerificationAdmission::record_attempt(
                &mut attempts,
                &format!("subject-{index}"),
                now,
            )
            .unwrap();
        }
        let denied =
            CandidateVerificationAdmission::record_attempt(&mut attempts, "unseen-subject", now)
                .unwrap_err();
        assert_eq!(denied.0, StatusCode::TOO_MANY_REQUESTS);
    }
}
