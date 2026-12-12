//! Read-only, on-demand observation of Chromium's visible security state.
//! Use a short-lived target socket; never change TLS policy or the shared
//! control/screencast session, and never forward the certificate chain.
use crate::cdp::{Cdp, Endpoint};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

const DEADLINE: Duration = Duration::from_secs(2);

fn https_document_url(frame: &Value) -> Option<Url> {
    if frame
        .get("unreachableUrl")
        .is_some_and(|value| value.as_str().is_some_and(|url| !url.is_empty()))
    {
        return None;
    }
    let mut url = Url::parse(frame["url"].as_str()?).ok()?;
    if let Some(fragment) = frame["urlFragment"].as_str() {
        url.set_fragment(Some(fragment.strip_prefix('#').unwrap_or(fragment)));
    }
    (url.scheme() == "https" && url.host_str().is_some()).then_some(url)
}

fn document(tree: &Value) -> Option<(String, String, Url)> {
    let frame = &tree["frameTree"]["frame"];
    let url = https_document_url(frame)?;
    let id = frame["id"].as_str().filter(|value| !value.is_empty())?;
    let loader = frame["loaderId"]
        .as_str()
        .filter(|value| !value.is_empty())?;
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

fn certificate_network_error(certificate: &Value) -> Option<&str> {
    let raw = certificate["certificateNetworkError"].as_str()?;
    let code = raw
        .strip_prefix("net::")
        .unwrap_or(raw)
        .strip_prefix("ERR_")?;
    (raw.len() <= 96
        && !code.is_empty()
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'))
    .then_some(raw)
}

fn certificate_texts(certificate: &Value, details: &mut Value) {
    for (field, output, limit) in [
        ("protocol", "protocol", 64),
        ("cipher", "cipher", 128),
        ("subjectName", "subject", 512),
        ("issuer", "issuer", 512),
    ] {
        if let Some(value) = bounded_text(&certificate[field], limit) {
            details[output] = json!(value);
        }
    }
}

fn certificate_dates(certificate: &Value, details: &mut Value) {
    for (field, output) in [("validFrom", "valid_from"), ("validTo", "valid_to")] {
        if let Some(value) = certificate[field]
            .as_f64()
            .filter(|value| value.is_finite() && (-62135596800. ..=253402300799.).contains(value))
        {
            details[output] = json!(value);
        }
    }
}

fn certificate_details(certificate: &Value) -> Option<Value> {
    let mut details = json!({});
    certificate_texts(certificate, &mut details);
    certificate_dates(certificate, &mut details);
    if let Some(error) = certificate_network_error(certificate) {
        details["network_error"] = json!(error);
    }
    details
        .as_object()
        .is_some_and(|map| !map.is_empty())
        .then_some(details)
}

fn valid_security_level(level: &str) -> bool {
    matches!(
        level,
        "secure" | "insecure" | "insecure-broken" | "neutral" | "info" | "unknown"
    )
}

fn security_summary(state: &Value) -> Option<Value> {
    let level = state["securityState"]
        .as_str()
        .filter(|value| valid_security_level(value))?;
    let mut result = json!({"state":level});
    if let Some(details) = state
        .get("certificateSecurityState")
        .filter(|value| value.is_object())
        .and_then(certificate_details)
    {
        result["certificate"] = details;
    }
    Some(result)
}

async fn page_document(cdp: &Cdp) -> Option<(String, String, Url)> {
    document(
        &cdp.call("Page.getFrameTree", json!({}), DEADLINE)
            .await
            .ok()?,
    )
}

async fn visible_security_change(
    events: &mut tokio::sync::broadcast::Receiver<crate::cdp::Event>,
) -> Option<Value> {
    loop {
        let event = events.recv().await.ok()?;
        if event.session_id.is_none() && event.method == "Security.visibleSecurityStateChanged" {
            return security_summary(&event.params["visibleSecurityState"]);
        }
    }
}

async fn observed_security(cdp: &Cdp, expected: &Url) -> Option<Value> {
    let before = page_document(cdp).await?;
    if &before.2 != expected {
        return None;
    }
    let mut events = cdp.events();
    cdp.call("Security.enable", json!({}), DEADLINE)
        .await
        .ok()?;
    let summary = visible_security_change(&mut events).await?;
    let after = page_document(cdp).await?;
    (before == after).then_some(summary)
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
        observed_security(&cdp, &expected).await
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
    }

    #[test]
    fn unknown_security_states_cannot_be_promoted_to_secure() {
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
