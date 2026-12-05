//! Read-only, on-demand observation of Chromium's visible security state.
//! Use a short-lived target socket; never change TLS policy or the shared
//! control/screencast session, and never forward the certificate chain.
use crate::cdp::{Cdp, Endpoint};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

const DEADLINE: Duration = Duration::from_secs(2);

fn document(tree: &Value) -> Option<(String, String, Url)> {
    let frame = &tree["frameTree"]["frame"];
    if frame
        .get("unreachableUrl")
        .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    let mut url = Url::parse(frame["url"].as_str()?).ok()?;
    if let Some(fragment) = frame["urlFragment"].as_str() {
        url.set_fragment(Some(fragment.strip_prefix('#').unwrap_or(fragment)));
    }
    if url.scheme() != "https" || url.host_str().is_none() {
        return None;
    }
    let id = frame["id"].as_str()?;
    let loader = frame["loaderId"].as_str()?;
    if id.is_empty() || loader.is_empty() {
        return None;
    }
    Some((id.into(), loader.into(), url))
}

fn bounded_text(value: &Value, limit: usize) -> Option<String> {
    let text: String = value
        .as_str()?
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect();
    (!text.is_empty()).then_some(text)
}

fn security_summary(state: &Value) -> Option<Value> {
    let level = state["securityState"].as_str()?;
    if !matches!(
        level,
        "secure" | "insecure" | "insecure-broken" | "neutral" | "info" | "unknown"
    ) {
        return None;
    }
    let mut result = json!({"state":level});
    if let Some(certificate) = state
        .get("certificateSecurityState")
        .filter(|v| v.is_object())
    {
        let mut details = json!({});
        for (source, target, limit) in [
            ("protocol", "protocol", 64),
            ("cipher", "cipher", 128),
            ("subjectName", "subject", 512),
            ("issuer", "issuer", 512),
        ] {
            if let Some(value) = bounded_text(&certificate[source], limit) {
                details[target] = json!(value);
            }
        }
        for (source, target) in [("validFrom", "valid_from"), ("validTo", "valid_to")] {
            if let Some(value) = certificate[source]
                .as_f64()
                .filter(|n| n.is_finite() && (-62135596800. ..=253402300799.).contains(n))
            {
                details[target] = json!(value);
            }
        }
        if let Some(error) = certificate["certificateNetworkError"].as_str().filter(|s| {
            s.len() <= 96
                && s.strip_prefix("net::")
                    .unwrap_or(s)
                    .strip_prefix("ERR_")
                    .is_some_and(|v| {
                        !v.is_empty()
                            && v.bytes()
                                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    })
        }) {
            details["network_error"] = json!(error);
        }
        if details.as_object().is_some_and(|v| !v.is_empty()) {
            result["certificate"] = details;
        }
    }
    Some(result)
}

pub(crate) async fn inspect(
    endpoint: &Endpoint,
    page_id: &str,
    expected_url: &str,
) -> Option<Value> {
    let expected = Url::parse(expected_url).ok()?;
    if expected.scheme() != "https" || expected.host_str().is_none() || expected_url.len() > 8192 {
        return None;
    }
    tokio::time::timeout(DEADLINE, async {
        let cdp = Cdp::connect_page(endpoint, page_id, DEADLINE).await.ok()?;
        let before = document(
            &cdp.call("Page.getFrameTree", json!({}), DEADLINE)
                .await
                .ok()?,
        )?;
        if before.2 != expected {
            return None;
        }
        let mut events = cdp.events();
        cdp.call("Security.enable", json!({}), DEADLINE)
            .await
            .ok()?;
        let summary = loop {
            let event = events.recv().await.ok()?;
            if event.session_id.is_none() && event.method == "Security.visibleSecurityStateChanged"
            {
                break security_summary(&event.params["visibleSecurityState"])?;
            }
        };
        let after = document(
            &cdp.call("Page.getFrameTree", json!({}), DEADLINE)
                .await
                .ok()?,
        )?;
        (before == after).then_some(summary)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn security_projection_is_bounded_and_excludes_raw_material() {
        let value = json!({"securityState":"insecure-broken", "certificateSecurityState": {
            "protocol":"TLS 1.3", "issuer":"Fixture CA", "subjectName":"fixture.test", "cipher":"AES_128_GCM",
            "validFrom":1700000000, "validTo":1800000000, "certificateNetworkError":"net::ERR_CERT_DATE_INVALID",
            "certificate":["raw-chain"], "unrelated":"secret"
        },"safetyTipInfo":{"safeUrl":"https://private.test"}});
        let summary = security_summary(&value).unwrap();
        assert_eq!(summary["state"], "insecure-broken");
        assert_eq!(summary["certificate"]["issuer"], "Fixture CA");
        assert_eq!(
            summary["certificate"]["network_error"],
            "net::ERR_CERT_DATE_INVALID"
        );
        assert!(!summary.to_string().contains("raw-chain"));
        assert!(!summary.to_string().contains("private.test"));
        assert!(security_summary(&json!({"securityState":"invented"})).is_none());
        assert_eq!(
            security_summary(&json!({"securityState":"unknown"})).unwrap(),
            json!({"state":"unknown"})
        );
    }
    #[test]
    fn document_requires_committed_https_identity() {
        let mut tree = json!({"frameTree":{"frame":{"id":"root","loaderId":"loader","url":"https://fixture.test/","urlFragment":"#fragment"}}});
        let before = document(&tree).unwrap();
        assert_eq!(before.2.as_str(), "https://fixture.test/#fragment");
        tree["frameTree"]["frame"]["loaderId"] = json!("other");
        assert_ne!(before, document(&tree).unwrap());
        tree["frameTree"]["frame"]["unreachableUrl"] = json!("https://fixture.test/");
        assert!(document(&tree).is_none());
    }
}
