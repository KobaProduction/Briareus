//! Bounded adaptation of the upstream label-strategy audit.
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
fn score(d: &LabelDescriptor) -> (usize, Value) {
    let n = d.name.to_ascii_lowercase();
    let b = if d.unbounded {
        "unbounded"
    } else {
        band(d.unique_values)
    };
    let (mut verdict, confidence, reason) = if d.unbounded
        || matches!(
            n.as_str(),
            "user_id"
                | "request_id"
                | "trace_id"
                | "span_id"
                | "session_id"
                | "transaction"
                | "uuid"
        ) {
        ("move_to_metadata", "high", "Unbounded identifier")
    } else if matches!(
        n.as_str(),
        "pod"
            | "node"
            | "container_id"
            | "instance"
            | "version"
            | "image"
            | "tag"
            | "process_id"
            | "filename"
    ) {
        (
            "move_to_metadata",
            "high",
            "Transient or frequently changing label",
        )
    } else {
        match (b, d.used_in_queries.as_str()) {
            ("extreme", _) => ("remove", "high", "Extreme cardinality"),
            ("very_high", "always") => ("review", "medium", "Verify all queries include the label"),
            ("very_high", _) => ("move_to_metadata", "high", "Very high cardinality"),
            ("high", "always" | "often") => ("keep", "medium", "Frequent query selector"),
            ("high", "rarely" | "never") => (
                "move_to_metadata",
                "high",
                "High cardinality rarely used in selectors",
            ),
            ("high", _) => ("review", "low", "Confirm query access pattern"),
            ("unknown", _) => ("review", "low", "Unknown cardinality"),
            _ => (
                "keep",
                if BASE.contains(&n.as_str()) {
                    "high"
                } else {
                    "medium"
                },
                "Bounded cardinality",
            ),
        }
    };
    let mut reasons = vec![reason];
    if d.value_kind.eq_ignore_ascii_case("dynamic") && d.unique_values >= 10 {
        reasons.push("Dynamic labels should have tightly bounded cardinality");
        if verdict == "keep" {
            verdict = "review";
        }
    }
    let priority = match verdict {
        "remove" => 0,
        "move_to_metadata" => 1,
        "review" => 3,
        _ => 4,
    };
    (
        priority,
        json!({"label":d.name,"uniqueValues":d.unique_values,"band":b,"verdict":verdict,"confidence":confidence,"reasons":reasons}),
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
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn loki_analysis(&self, p: &LokiAnalysis) -> Result<Value, HandError> {
        if p.labels.len() > 100
            || p.expected_base_labels.len() > 100
            || p.labels.iter().any(|d| {
                !label_name(&d.name)
                    || d.sample_values.len() > 50
                    || d.sample_values.iter().any(|x| x.len() > 4096)
            })
        {
            return Err(invalid("invalid label hints"));
        }
        let cap = p.max_labels.unwrap_or(50);
        if !(1..=50).contains(&cap) {
            return Err(invalid("maxLabels must be 1..50"));
        }
        self.connection(&p.account_id).await?;
        let mut labels: BTreeMap<String, LabelDescriptor> = p
            .labels
            .iter()
            .map(|d| {
                (
                    d.name.clone(),
                    LabelDescriptor {
                        name: d.name.clone(),
                        unique_values: d.unique_values,
                        sample_values: d.sample_values.clone(),
                        unbounded: d.unbounded,
                        used_in_queries: d.used_in_queries.clone(),
                        value_kind: d.value_kind.clone(),
                    },
                )
            })
            .collect();
        let mut truncated = false;
        if let Some(ds) = p.datasource_uid.as_deref() {
            let (a, b) = range(p.start_rfc3339.as_deref(), p.end_rfc3339.as_deref())?;
            if b - a > 86_400_000 {
                return Err(invalid("label audit window must be <=24h"));
            }
            let start = (i128::from(a) * 1_000_000).to_string();
            let end = (i128::from(b) * 1_000_000).to_string();
            let q = [("start", start.as_str()), ("end", end.as_str())];
            let names = strings(
                &self
                    .datasource_read(
                        &p.account_id,
                        ds,
                        "loki",
                        &["loki", "api", "v1", "labels"],
                        &q,
                    )
                    .await?,
            )?;
            let unique: BTreeSet<_> = names.into_iter().collect();
            truncated = unique.len() > cap;
            for n in unique.into_iter().take(cap) {
                if !label_name(&n) {
                    return Err(HandError::InvalidResponse);
                }
                let values = strings(
                    &self
                        .datasource_read(
                            &p.account_id,
                            ds,
                            "loki",
                            &["loki", "api", "v1", "label", &n, "values"],
                            &q,
                        )
                        .await?,
                )?;
                let values: BTreeSet<_> = values.into_iter().collect();
                let d = labels.entry(n.clone()).or_insert_with(|| LabelDescriptor {
                    name: n,
                    ..Default::default()
                });
                d.unique_values = values.len() as i64;
                d.sample_values = values.into_iter().take(5).collect();
            }
        }
        if labels.is_empty() {
            return Err(invalid("provide labels or a Loki datasource"));
        }
        let mode = match (p.datasource_uid.is_some(), p.labels.is_empty()) {
            (true, true) => "live",
            (true, false) => "hybrid",
            _ => "static",
        };
        let mut present: BTreeSet<_> = labels.keys().map(|n| n.to_ascii_lowercase()).collect();
        for group in [
            ["env", "environment"],
            ["app", "service"],
            ["team", "squad"],
        ] {
            if group.iter().any(|n| present.contains(*n)) {
                present.extend(group.iter().map(|n| n.to_string()));
            }
        }
        let expected = if p.expected_base_labels.is_empty() {
            BASE.iter().map(|n| n.to_string()).collect()
        } else {
            p.expected_base_labels.clone()
        };
        let missing: Vec<_> = expected
            .into_iter()
            .filter(|n| !present.contains(&n.to_ascii_lowercase()))
            .collect();
        let mut verdicts: Vec<_> = labels.values().map(score).collect();
        verdicts.sort_by_key(|(i, _)| *i);
        let recommended: Vec<_> = verdicts
            .iter()
            .filter(|(i, _)| *i == 4)
            .map(|(_, v)| v["label"].clone())
            .collect();
        let mut normalized = Vec::new();
        for d in labels.values() {
            let mut values: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
            for v in &d.sample_values {
                values.entry(v.to_lowercase()).or_default().insert(v);
            }
            if values.values().any(|v| v.len() > 1) {
                normalized.push(format!("Label {} contains mixed-case values", d.name));
            }
        }
        let naming: Vec<_> = labels
            .keys()
            .filter(|n| {
                labels
                    .keys()
                    .any(|other| *n != other && n.eq_ignore_ascii_case(other))
            })
            .cloned()
            .collect();
        Ok(
            json!({"audit":{"mode":mode,"summary":format!("{} label audit: {} measured or supplied labels",mode,labels.len()),"verdicts":verdicts.into_iter().map(|(_,v)|v).collect::<Vec<_>>(),"missingBaseLabels":missing,"normalizationIssues":normalized,"namingIssues":naming,"recommendedLabelSet":recommended,"truncated":truncated},"limitations":["Query performance diagnosis is not ported; cardinalities reflect the requested window and provider results."]}),
        )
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
