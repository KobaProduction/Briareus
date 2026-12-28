use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use uuid::Uuid;

pub fn now() -> i64 {
    Utc::now().timestamp_millis()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Plan {
    Once { at: i64 },
    Interval { seconds: u64 },
    Idle { seconds: u64 },
    Cron { expression: String },
}

fn next_cron(expression: &str, after: i64) -> Result<i64> {
    ensure!(
        expression.len() <= 128 && expression.split_whitespace().count() == 5,
        "invalid cron"
    );
    let cron = cron::Schedule::from_str(&format!("0 {expression}"))?;
    let time =
        DateTime::<Utc>::from_timestamp_millis(after).ok_or_else(|| anyhow::anyhow!("time"))?;
    let next = cron
        .after(&time)
        .next()
        .ok_or_else(|| anyhow::anyhow!("no next run"))?;
    Ok(next.timestamp_millis())
}

impl Plan {
    pub fn deadline(&self, from: i64) -> Result<i64> {
        match self {
            Self::Once { at } => {
                ensure!(
                    *at > 0 && DateTime::<Utc>::from_timestamp_millis(*at).is_some(),
                    "invalid date"
                );
                Ok(*at)
            }
            Self::Interval { seconds } | Self::Idle { seconds } => {
                ensure!((1..=31_536_000).contains(seconds), "invalid period");
                Ok(from.saturating_add((*seconds as i64) * 1000))
            }
            Self::Cron { expression } => next_cron(expression, from),
        }
    }

    pub(crate) fn recurring(&self) -> bool {
        matches!(self, Self::Interval { .. } | Self::Cron { .. })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: String,
    pub resource_id: String,
    pub plan: Plan,
    pub run_at: i64,
    pub revision: i64,
    pub status: String,
    pub max_attempts: u32,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub last_activity: i64,
    #[serde(default)]
    pub generation: String,
    #[serde(default)]
    pub resume: Option<String>,
    #[serde(flatten)]
    pub(crate) execution: Execution,
}

/// Persisted inline so existing JSON rows and owner API responses keep the same keys.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Execution {
    pub attempts: u32,
    pub locked_until: Option<i64>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub(crate) instance: String,
    #[serde(default)]
    pub(crate) effect_pending: bool,
    #[serde(skip)]
    pub(crate) claim_token: Option<String>,
    #[serde(default)]
    pub(crate) cap: Option<i64>,
    #[serde(default)]
    pub(crate) cancelled_at: Option<i64>,
}

impl Job {
    pub fn attempts(&self) -> u32 {
        self.execution.attempts
    }

    pub fn locked_until(&self) -> Option<i64> {
        self.execution.locked_until
    }

    pub fn custom(&self) -> bool {
        self.execution.custom
    }

    pub fn last_error(&self) -> Option<&str> {
        self.execution.last_error.as_deref()
    }
    pub fn idle_timeout(&self, default: std::time::Duration) -> std::time::Duration {
        if self.manual {
            return std::time::Duration::ZERO;
        }
        if let Plan::Idle { seconds } = self.plan
            && self.execution.custom
        {
            return std::time::Duration::from_secs(seconds);
        }
        default
    }

    pub fn new(kind: &str, resource: &str, plan: Plan) -> Result<Self> {
        let ts = now();
        Self::validate_resource(kind, resource)?;
        Self::pending(kind, resource, plan, ts)
    }

    fn pending(kind: &str, resource: &str, plan: Plan, ts: i64) -> Result<Self> {
        Ok(Self {
            id: Uuid::new_v4().to_string(),
            kind: kind.into(),
            resource_id: resource.into(),
            run_at: plan.deadline(ts)?,
            plan,
            revision: 1,
            status: "pending".into(),
            max_attempts: 6,
            created_at: ts,
            updated_at: ts,
            manual: false,
            last_activity: ts,
            generation: String::new(),
            resume: None,
            execution: Execution::default(),
        })
    }

    fn validate_resource(kind: &str, resource: &str) -> Result<()> {
        ensure!(
            !resource.is_empty()
                && resource.len() <= 512
                && !resource.chars().any(char::is_control),
            "invalid resource"
        );
        ensure!(
            !kind.is_empty()
                && kind.len() <= 64
                && kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "invalid kind"
        );
        Ok(())
    }

    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "retry" | "running")
    }
    pub(crate) fn next(&self) -> Option<i64> {
        self.active()
            .then_some(self.execution.locked_until.unwrap_or(self.run_at))
    }

    pub(crate) fn reschedule(&mut self, at: i64) {
        self.status = "pending".into();
        self.execution.cancelled_at = None;
        self.execution.attempts = 0;
        self.execution.last_error = None;
        self.run_at = at;
        self.execution.locked_until = None;
    }

    pub(crate) fn complete(&mut self, outcome: &Outcome, ts: i64) {
        self.execution.locked_until = None;
        self.execution.effect_pending = false;
        if !matches!(
            outcome,
            Outcome::Deferred(_) | Outcome::Retry(_) | Outcome::RetryFrom(_, _)
        ) {
            self.manual = false;
        }
        self.execution.last_error = None;
        if matches!(outcome, Outcome::Done | Outcome::Cancelled) {
            self.resume = None;
        }
        self.apply_outcome(outcome, ts);
    }

    fn defer(&mut self, at: i64) {
        // A busy resource did not consume an attempt. Do not forgive
        // preceding failures in this series either.
        self.execution.attempts = self.execution.attempts.saturating_sub(1);
        self.status = "pending".into();
        self.run_at = at;
    }

    fn apply_outcome(&mut self, outcome: &Outcome, ts: i64) {
        match outcome {
            Outcome::Done if self.plan.recurring() => match self.plan.deadline(ts) {
                Ok(at) => self.reschedule(at),
                Err(_) => self.status = "failed".into(),
            },
            Outcome::Done => self.status = "completed".into(),
            Outcome::Deferred(at) => self.defer(*at),
            Outcome::Retry(reason) => self.fail(reason, ts),
            Outcome::RetryFrom(phase, reason) => {
                self.resume = Some((*phase).into());
                self.fail(reason, ts);
            }
            Outcome::Blocked(reason) => {
                self.status = "failed".into();
                self.execution.last_error = Some((*reason).into());
            }
            Outcome::Cancelled => self.status = "cancelled".into(),
        }
    }

    fn fail(&mut self, reason: &str, ts: i64) {
        self.execution.last_error = Some(reason.into());
        if self.execution.attempts >= self.max_attempts {
            self.exhausted(reason, ts);
            return;
        }
        self.status = "retry".into();
        self.run_at =
            ts + (5_000_i64 << self.execution.attempts.saturating_sub(1).min(6)).min(300_000);
    }
    fn exhausted(&mut self, reason: &str, ts: i64) {
        self.manual = false;
        // Each confirmed failure consumes a bounded retry series. Local idle
        // resources still need cleanup after a service outage. Unknown
        // external outcomes use Blocked and never enter this path.
        let next = match self.plan {
            Plan::Idle { .. } => Some(ts.saturating_add(300_000)),
            _ if self.plan.recurring() => self.plan.deadline(ts).ok(),
            _ => None,
        };
        if let Some(next) = next {
            self.reschedule(next);
            self.resume = None;
            self.execution.last_error = Some(reason.into());
            return;
        }
        self.status = "failed".into();
    }
}

#[derive(Debug)]
pub enum Outcome {
    Done,
    Deferred(i64),
    Retry(&'static str),
    RetryFrom(&'static str, &'static str),
    Blocked(&'static str),
    Cancelled,
}

impl Outcome {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Done => "success",
            Self::Deferred(_) => "deferred",
            Self::Retry(_) | Self::RetryFrom(_, _) | Self::Blocked(_) => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Run,
    Cancel,
    Edit { plan: Plan },
}

#[derive(Serialize, Deserialize)]
pub struct Run {
    pub job_id: String,
    pub started_at: i64,
    pub finished_at: i64,
    pub outcome: String,
    pub error: Option<String>,
    pub attempt: u32,
    pub scheduled_at: i64,
}
