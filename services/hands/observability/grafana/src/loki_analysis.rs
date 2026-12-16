//! Bounded adaptation of the upstream label-strategy audit.
use crate::upstream::{DatasourceKind, DatasourceRead};
use crate::{
    cloud::range,
    grafana::{GrafanaApi, invalid},
};
use briareus_hand_core::{AccountDirectory, HandError};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelDescriptor {
    name: String,
    #[serde(default)]
    unique_values: i64,
    #[serde(default)]
    sample_values: Vec<String>,
    #[serde(default)]
    unbounded: bool,
    #[serde(default)]
    used_in_queries: String,
    #[serde(default)]
    value_kind: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LokiAnalysis {
    #[serde(rename = "account_id")]
    pub account_id: String,
    datasource_uid: Option<String>,
    #[serde(default)]
    labels: Vec<LabelDescriptor>,
    max_labels: Option<usize>,
    start_rfc3339: Option<String>,
    end_rfc3339: Option<String>,
    #[serde(default)]
    expected_base_labels: Vec<String>,
}
const BASE: &[&str] = &[
    "app",
    "service",
    "env",
    "cluster",
    "region",
    "level",
    "job",
    "team",
    "source",
    "classification",
];
fn label_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 256
        && n.bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}
fn band(n: i64) -> &'static str {
    match n {
        ..=0 => "unknown",
        1..=9 => "low",
        10..=99 => "medium",
        100..=999 => "high",
        1000..=9999 => "very_high",
        _ => "extreme",
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum LabelVerdict {
    Remove,
    MoveToMetadata,
    Review,
    Keep,
}

impl LabelVerdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Remove => "remove",
            Self::MoveToMetadata => "move_to_metadata",
            Self::Review => "review",
            Self::Keep => "keep",
        }
    }

    fn priority(self) -> usize {
        match self {
            Self::Remove => 0,
            Self::MoveToMetadata => 1,
            Self::Review => 3,
            Self::Keep => 4,
        }
    }
}

struct LabelDecision {
    verdict: LabelVerdict,
    confidence: &'static str,
    reasons: Vec<&'static str>,
}

impl LabelDecision {
    fn new(verdict: LabelVerdict, confidence: &'static str, reason: &'static str) -> Self {
        Self {
            verdict,
            confidence,
            reasons: vec![reason],
        }
    }
}

const IDENTIFIER_LABELS: &[&str] = &[
    "user_id",
    "request_id",
    "trace_id",
    "span_id",
    "session_id",
    "transaction",
    "uuid",
];

fn identifier_label_decision(descriptor: &LabelDescriptor, name: &str) -> Option<LabelDecision> {
    if descriptor.unbounded || IDENTIFIER_LABELS.contains(&name) {
        Some(LabelDecision::new(
            LabelVerdict::MoveToMetadata,
            "high",
            "Unbounded identifier",
        ))
    } else {
        None
    }
}

const TRANSIENT_LABELS: &[&str] = &[
    "pod",
    "node",
    "container_id",
    "instance",
    "version",
    "image",
    "tag",
    "process_id",
    "filename",
];

fn transient_label_decision(name: &str) -> Option<LabelDecision> {
    if TRANSIENT_LABELS.contains(&name) {
        Some(LabelDecision::new(
            LabelVerdict::MoveToMetadata,
            "high",
            "Transient or frequently changing label",
        ))
    } else {
        None
    }
}

fn very_high_cardinality_decision(usage: &str) -> LabelDecision {
    if usage == "always" {
        LabelDecision::new(
            LabelVerdict::Review,
            "medium",
            "Verify all queries include the label",
        )
    } else {
        LabelDecision::new(
            LabelVerdict::MoveToMetadata,
            "high",
            "Very high cardinality",
        )
    }
}

fn high_cardinality_decision(usage: &str) -> LabelDecision {
    match usage {
        "always" | "often" => {
            LabelDecision::new(LabelVerdict::Keep, "medium", "Frequent query selector")
        }
        "rarely" | "never" => LabelDecision::new(
            LabelVerdict::MoveToMetadata,
            "high",
            "High cardinality rarely used in selectors",
        ),
        _ => LabelDecision::new(LabelVerdict::Review, "low", "Confirm query access pattern"),
    }
}

fn bounded_cardinality_decision(name: &str) -> LabelDecision {
    LabelDecision::new(
        LabelVerdict::Keep,
        if BASE.contains(&name) {
            "high"
        } else {
            "medium"
        },
        "Bounded cardinality",
    )
}

fn high_cardinality_band_decision(cardinality: &str, usage: &str) -> Option<LabelDecision> {
    match cardinality {
        "extreme" => Some(LabelDecision::new(
            LabelVerdict::Remove,
            "high",
            "Extreme cardinality",
        )),
        "very_high" => Some(very_high_cardinality_decision(usage)),
        "high" => Some(high_cardinality_decision(usage)),
        "unknown" => Some(LabelDecision::new(
            LabelVerdict::Review,
            "low",
            "Unknown cardinality",
        )),
        _ => None,
    }
}

fn cardinality_label_decision(name: &str, cardinality: &str, usage: &str) -> LabelDecision {
    high_cardinality_band_decision(cardinality, usage)
        .unwrap_or_else(|| bounded_cardinality_decision(name))
}

fn apply_dynamic_label_policy(decision: &mut LabelDecision, descriptor: &LabelDescriptor) {
    if descriptor.value_kind.eq_ignore_ascii_case("dynamic") && descriptor.unique_values >= 10 {
        decision
            .reasons
            .push("Dynamic labels should have tightly bounded cardinality");
        if decision.verdict == LabelVerdict::Keep {
            decision.verdict = LabelVerdict::Review;
        }
    }
}

fn label_decision(descriptor: &LabelDescriptor, name: &str, cardinality: &str) -> LabelDecision {
    let mut decision = identifier_label_decision(descriptor, name)
        .or_else(|| transient_label_decision(name))
        .unwrap_or_else(|| {
            cardinality_label_decision(name, cardinality, &descriptor.used_in_queries)
        });
    apply_dynamic_label_policy(&mut decision, descriptor);
    decision
}

fn score(descriptor: &LabelDescriptor) -> (usize, Value) {
    let name = descriptor.name.to_ascii_lowercase();
    let cardinality = if descriptor.unbounded {
        "unbounded"
    } else {
        band(descriptor.unique_values)
    };
    let decision = label_decision(descriptor, &name, cardinality);
    (
        decision.verdict.priority(),
        json!({
            "label":descriptor.name,
            "uniqueValues":descriptor.unique_values,
            "band":cardinality,
            "verdict":decision.verdict.as_str(),
            "confidence":decision.confidence,
            "reasons":decision.reasons,
        }),
    )
}
fn strings(v: &Value) -> Result<Vec<String>, HandError> {
    if v["status"] != "success" {
        return Err(HandError::InvalidResponse);
    }
    v["data"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_owned)
                .ok_or(HandError::InvalidResponse)
        })
        .collect()
}
fn validate_loki_input(input: &LokiAnalysis) -> Result<usize, HandError> {
    if input.labels.len() > 100
        || input.expected_base_labels.len() > 100
        || input.labels.iter().any(|label| {
            !label_name(&label.name)
                || label.sample_values.len() > 50
                || label.sample_values.iter().any(|value| value.len() > 4096)
        })
    {
        return Err(invalid("invalid label hints"));
    }
    let cap = input.max_labels.unwrap_or(50);
    if !(1..=50).contains(&cap) {
        return Err(invalid("maxLabels must be 1..50"));
    }
    Ok(cap)
}

fn supplied_labels(input: &LokiAnalysis) -> BTreeMap<String, LabelDescriptor> {
    input
        .labels
        .iter()
        .map(|descriptor| {
            (
                descriptor.name.clone(),
                LabelDescriptor {
                    name: descriptor.name.clone(),
                    unique_values: descriptor.unique_values,
                    sample_values: descriptor.sample_values.clone(),
                    unbounded: descriptor.unbounded,
                    used_in_queries: descriptor.used_in_queries.clone(),
                    value_kind: descriptor.value_kind.clone(),
                },
            )
        })
        .collect()
}

fn loki_query_window(input: &LokiAnalysis) -> Result<(String, String), HandError> {
    let (start, end) = range(input.start_rfc3339.as_deref(), input.end_rfc3339.as_deref())?;
    if end - start > 86_400_000 {
        return Err(invalid("label audit window must be <=24h"));
    }
    Ok((
        (i128::from(start) * 1_000_000).to_string(),
        (i128::from(end) * 1_000_000).to_string(),
    ))
}

fn analysis_mode(input: &LokiAnalysis) -> &'static str {
    match (input.datasource_uid.is_some(), input.labels.is_empty()) {
        (true, true) => "live",
        (true, false) => "hybrid",
        _ => "static",
    }
}

fn present_base_labels(labels: &BTreeMap<String, LabelDescriptor>) -> BTreeSet<String> {
    let mut present: BTreeSet<_> = labels
        .keys()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    for group in [
        ["env", "environment"],
        ["app", "service"],
        ["team", "squad"],
    ] {
        if group.iter().any(|name| present.contains(*name)) {
            present.extend(group.iter().map(|name| name.to_string()));
        }
    }
    present
}

fn missing_base_labels(
    input: &LokiAnalysis,
    labels: &BTreeMap<String, LabelDescriptor>,
) -> Vec<String> {
    let expected = if input.expected_base_labels.is_empty() {
        BASE.iter().map(|name| name.to_string()).collect()
    } else {
        input.expected_base_labels.clone()
    };
    let present = present_base_labels(labels);
    expected
        .into_iter()
        .filter(|name| !present.contains(&name.to_ascii_lowercase()))
        .collect()
}

fn label_recommendations(labels: &BTreeMap<String, LabelDescriptor>) -> (Vec<Value>, Vec<Value>) {
    let mut scored: Vec<_> = labels.values().map(score).collect();
    scored.sort_by_key(|(priority, _)| *priority);
    let recommended = scored
        .iter()
        .filter(|(priority, _)| *priority == 4)
        .map(|(_, verdict)| verdict["label"].clone())
        .collect();
    let verdicts = scored.into_iter().map(|(_, verdict)| verdict).collect();
    (verdicts, recommended)
}

fn normalization_issues(labels: &BTreeMap<String, LabelDescriptor>) -> Vec<String> {
    let mut issues = Vec::new();
    for descriptor in labels.values() {
        let mut values: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        for value in &descriptor.sample_values {
            values
                .entry(value.to_lowercase())
                .or_default()
                .insert(value);
        }
        if values.values().any(|variants| variants.len() > 1) {
            issues.push(format!(
                "Label {} contains mixed-case values",
                descriptor.name
            ));
        }
    }
    issues
}

fn naming_issues(labels: &BTreeMap<String, LabelDescriptor>) -> Vec<String> {
    labels
        .keys()
        .filter(|name| {
            labels
                .keys()
                .any(|other| *name != other && name.eq_ignore_ascii_case(other))
        })
        .cloned()
        .collect()
}

struct LokiAuditSummary {
    mode: &'static str,
    missing_base_labels: Vec<String>,
    verdicts: Vec<Value>,
    normalization_issues: Vec<String>,
    naming_issues: Vec<String>,
    recommended: Vec<Value>,
}

fn loki_audit_summary(
    input: &LokiAnalysis,
    labels: &BTreeMap<String, LabelDescriptor>,
) -> LokiAuditSummary {
    let (verdicts, recommended) = label_recommendations(labels);
    LokiAuditSummary {
        mode: analysis_mode(input),
        missing_base_labels: missing_base_labels(input, labels),
        verdicts,
        normalization_issues: normalization_issues(labels),
        naming_issues: naming_issues(labels),
        recommended,
    }
}

fn loki_audit_response(
    input: &LokiAnalysis,
    labels: &BTreeMap<String, LabelDescriptor>,
    truncated: bool,
) -> Value {
    let summary = loki_audit_summary(input, labels);
    json!({
        "audit": {
            "mode": summary.mode,
            "summary": format!("{} label audit: {} measured or supplied labels", summary.mode, labels.len()),
            "verdicts": summary.verdicts,
            "missingBaseLabels": summary.missing_base_labels,
            "normalizationIssues": summary.normalization_issues,
            "namingIssues": summary.naming_issues,
            "recommendedLabelSet": summary.recommended,
            "truncated": truncated
        },
        "limitations": [
            "Query performance diagnosis is not ported; cardinalities reflect the requested window and provider results."
        ]
    })
}

impl<D: AccountDirectory> GrafanaApi<D> {
    async fn live_label_names(
        &self,
        input: &LokiAnalysis,
        query: &[(&str, &str)],
    ) -> Result<BTreeSet<String>, HandError> {
        let datasource = input
            .datasource_uid
            .as_deref()
            .ok_or_else(|| invalid("Loki datasource required"))?;
        let response = self
            .datasource_read(
                &input.account_id,
                datasource,
                DatasourceRead::new(
                    DatasourceKind::Loki,
                    &["loki", "api", "v1", "labels"],
                    query,
                ),
            )
            .await?;
        Ok(strings(&response)?.into_iter().collect())
    }

    async fn live_label_values(
        &self,
        input: &LokiAnalysis,
        query: &[(&str, &str)],
        name: &str,
    ) -> Result<BTreeSet<String>, HandError> {
        let datasource = input
            .datasource_uid
            .as_deref()
            .ok_or_else(|| invalid("Loki datasource required"))?;
        let response = self
            .datasource_read(
                &input.account_id,
                datasource,
                DatasourceRead::new(
                    DatasourceKind::Loki,
                    &["loki", "api", "v1", "label", name, "values"],
                    query,
                ),
            )
            .await?;
        Ok(strings(&response)?.into_iter().collect())
    }

    async fn merge_live_label(
        &self,
        input: &LokiAnalysis,
        query: &[(&str, &str)],
        labels: &mut BTreeMap<String, LabelDescriptor>,
        name: String,
    ) -> Result<(), HandError> {
        if !label_name(&name) {
            return Err(HandError::InvalidResponse);
        }
        let values = self.live_label_values(input, query, &name).await?;
        let descriptor = labels
            .entry(name.clone())
            .or_insert_with(|| LabelDescriptor {
                name,
                ..Default::default()
            });
        descriptor.unique_values = values.len() as i64;
        descriptor.sample_values = values.into_iter().take(5).collect();
        Ok(())
    }

    async fn collect_live_labels(
        &self,
        input: &LokiAnalysis,
        labels: &mut BTreeMap<String, LabelDescriptor>,
        cap: usize,
    ) -> Result<bool, HandError> {
        if input.datasource_uid.is_none() {
            return Ok(false);
        }
        let (start, end) = loki_query_window(input)?;
        let query = [("start", start.as_str()), ("end", end.as_str())];
        let names = self.live_label_names(input, &query).await?;
        let truncated = names.len() > cap;
        for name in names.into_iter().take(cap) {
            self.merge_live_label(input, &query, labels, name).await?;
        }
        Ok(truncated)
    }

    pub async fn loki_analysis(&self, input: &LokiAnalysis) -> Result<Value, HandError> {
        let cap = validate_loki_input(input)?;
        self.connection(&input.account_id).await?;
        let mut labels = supplied_labels(input);
        let truncated = self.collect_live_labels(input, &mut labels, cap).await?;
        if labels.is_empty() {
            return Err(invalid("provide labels or a Loki datasource"));
        }
        Ok(loki_audit_response(input, &labels, truncated))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scores() {
        let d = LabelDescriptor {
            name: "trace_id".into(),
            unique_values: 5,
            ..Default::default()
        };
        assert_eq!(score(&d).1["verdict"], "move_to_metadata");
        assert_eq!(band(10000), "extreme");
    }
}
