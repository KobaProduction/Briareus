//! Anonymous documentation index and Markdown reads, based on the upstream
//! mcp-doc-server v1.0.0 index/excerpt contract. No arbitrary URL fetches.
use crate::grafana::{GrafanaApi, invalid};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::{ApiSegment, JsonHttp},
};
use reqwest::{
    Url,
    header::{ACCEPT, HeaderMap, HeaderValue},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocsSearch {
    pub account_id: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    product: String,
    limit: Option<usize>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocsGet {
    pub account_id: String,
    url: String,
    #[serde(default)]
    outline_only: bool,
    #[serde(default)]
    section: String,
    offset: Option<usize>,
    limit: Option<usize>,
}
fn client() -> Result<JsonHttp, HandError> {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("text/markdown"));
    JsonHttp::anonymous("https://grafana.com", true, None, headers)
}
fn path(raw: &str) -> Result<Vec<String>, HandError> {
    let u = Url::parse(raw).map_err(|_| invalid("invalid Grafana docs URL"))?;
    if u.scheme() != "https"
        || u.host_str() != Some("grafana.com")
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !u.path().starts_with("/docs/")
    {
        return Err(invalid(
            "only canonical https://grafana.com/docs/ URLs are allowed",
        ));
    }
    let mut parts: Vec<String> = u
        .path()
        .trim_end_matches('/')
        .trim_start_matches('/')
        .split('/')
        .map(str::to_owned)
        .collect();
    if parts.len() < 2
        || parts.len() > 30
        || parts
            .iter()
            .any(|s| s.is_empty() || s.len() > 256 || s.contains('%'))
    {
        return Err(invalid("invalid documentation path"));
    }
    let last = parts.last_mut().ok_or(HandError::InvalidResponse)?;
    if !last.ends_with(".md") {
        last.push_str(".md");
    }
    Ok(parts)
}
#[derive(Clone)]
struct Entry {
    title: String,
    url: String,
    description: String,
    product: String,
}
fn index(s: &str) -> Vec<Entry> {
    let mut product = String::new();
    let mut entries = Vec::new();
    for line in s.trim_start_matches('\u{feff}').lines() {
        if let Some(h) = line.strip_prefix("## ") {
            product = h
                .trim_end_matches(" documentation")
                .trim_end_matches(" Documentation")
                .to_owned();
            continue;
        }
        if product.is_empty()
            || matches!(product.as_str(), "Documentation home" | "Copyright notice")
        {
            continue;
        }
        let Some((title, rest)) = line.strip_prefix("- [").and_then(|s| s.split_once("](")) else {
            continue;
        };
        let Some((url, description)) = rest.split_once(')') else {
            continue;
        };
        if path(url).is_ok() {
            entries.push(Entry {
                title: title.to_owned(),
                url: url.to_owned(),
                description: description.trim_start_matches(':').trim().to_owned(),
                product: product.clone(),
            });
        }
    }
    entries
}
fn words(s: &str) -> BTreeSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}
fn search(entries: &[Entry], p: &DocsSearch, n: usize) -> Value {
    let mut products = BTreeMap::new();
    for e in entries {
        *products.entry(&e.product).or_insert(0usize) += 1;
    }
    if p.query.trim().is_empty() {
        return json!({"products":products.into_iter().map(|(name,count)|json!({"name":name,"count":count})).collect::<Vec<_>>().as_slice()});
    }
    let tokens = words(&p.query);
    let q = p.query.to_lowercase();
    let filter = p.product.trim().to_lowercase();
    let mut scored = Vec::new();
    for e in entries {
        if !filter.is_empty() && !e.product.to_lowercase().contains(&filter) {
            continue;
        }
        let title = words(&e.title);
        let desc = words(&e.description);
        let score = tokens
            .iter()
            .map(|t| usize::from(title.contains(t)) * 3 + usize::from(desc.contains(t)))
            .sum::<usize>();
        if score > 0 {
            scored.push((
                score + usize::from(e.title.to_lowercase().contains(&q)) * 5,
                e,
            ));
        }
    }
    scored.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.title.cmp(&y.title)));
    json!({"results":scored.into_iter().take(n).map(|(_,e)|json!({"title":e.title,"url":e.url,"description":e.description,"product":e.product})).collect::<Vec<_>>()})
}
#[derive(Clone)]
struct Heading {
    level: usize,
    text: String,
    line: usize,
}
fn headings(lines: &[&str]) -> Vec<Heading> {
    let mut result = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            continue;
        }
        let bytes = trimmed.as_bytes();
        if let Some(&c) = bytes.first().filter(|c| matches!(c, b'`' | b'~')) {
            let count = bytes.iter().take_while(|b| **b == c).count();
            if count >= 3 {
                match fence {
                    Some((f, n)) if f == c && count >= n && trimmed[count..].trim().is_empty() => {
                        fence = None
                    }
                    None => fence = Some((c, count)),
                    _ => {}
                }
                continue;
            }
        }
        if fence.is_some() {
            continue;
        }
        let level = bytes.iter().take_while(|b| **b == b'#').count();
        if (1..=6).contains(&level) && bytes.get(level) == Some(&b' ') {
            let text = trimmed[level + 1..].trim().trim_end_matches('#').trim();
            if !text.is_empty() {
                result.push(Heading {
                    level,
                    text: text.to_owned(),
                    line: i,
                });
            }
        }
    }
    result
}
fn excerpt(s: &str, p: &DocsGet, n: usize) -> Result<Value, HandError> {
    let lines: Vec<_> = s.lines().collect();
    let hs = headings(&lines);
    if p.outline_only {
        return Ok(
            json!({"url":p.url,"headings":hs.iter().take(500).map(|h|json!({"level":h.level,"text":h.text,"line":h.line+1})).collect::<Vec<_>>(),"truncated":hs.len()>500}),
        );
    }
    let mut start = p.offset.unwrap_or(0).min(lines.len());
    let mut end = lines.len();
    if !p.section.is_empty() {
        let h = hs
            .iter()
            .find(|h| h.text.eq_ignore_ascii_case(&p.section))
            .ok_or_else(|| invalid("section not found; request outline_only"))?;
        end = hs
            .iter()
            .find(|x| x.line > h.line && x.level <= h.level)
            .map_or(lines.len(), |x| x.line);
        start = h.line.saturating_add(p.offset.unwrap_or(0)).min(end);
    }
    end = end.min(start.saturating_add(n));
    let mut content = String::new();
    let mut returned = 0;
    for line in &lines[start..end] {
        if content.len() + line.len() + 1 > 64 * 1024 {
            break;
        }
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(line);
        returned += 1;
    }
    Ok(
        json!({"url":p.url,"content":content,"total_lines":lines.len(),"returned_range":[start+1,start+returned],"truncated":start+returned<end}),
    )
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn search_docs(&self, p: &DocsSearch) -> Result<Value, HandError> {
        let n = p.limit.unwrap_or(5);
        if !(1..=50).contains(&n) || p.query.len() > 512 || p.product.len() > 256 {
            return Err(invalid("invalid docs search parameters"));
        }
        self.connection(&p.account_id).await?;
        let data = client()?
            .read_text(
                &[ApiSegment::Literal("llms-full.txt")],
                &[],
                10 * 1024 * 1024,
            )
            .await?;
        let entries = index(&data);
        if entries.is_empty() {
            return Err(HandError::InvalidResponse);
        }
        Ok(search(&entries, p, n))
    }
    pub async fn get_doc(&self, p: &DocsGet) -> Result<Value, HandError> {
        let n = p.limit.unwrap_or(80);
        if !(1..=500).contains(&n) || p.section.len() > 512 || p.url.len() > 2048 {
            return Err(invalid("invalid docs excerpt parameters"));
        }
        let parts = path(&p.url)?;
        self.connection(&p.account_id).await?;
        let seg: Vec<_> = parts.iter().map(|s| ApiSegment::Literal(s)).collect();
        let data = client()?.read_text(&seg, &[], 2 * 1024 * 1024).await?;
        if data.trim().is_empty()
            || data.trim_start().starts_with("<!DOCTYPE")
            || data.trim_start().starts_with("<html")
        {
            return Err(HandError::InvalidResponse);
        }
        excerpt(&data, p, n)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn docs_allowlist_and_outline() {
        assert!(path("https://grafana.com/docs/loki/latest/").is_ok());
        assert!(path("https://grafana.com.evil.test/docs/a").is_err());
        assert!(path("https://grafana.com/docs/%2e%2e/api/a").is_err());
        assert_eq!(headings(&["# A", "```", "# B", "```", "## C"]).len(), 2);
        assert_eq!(index("## Grafana Loki documentation\n- [Logs](https://grafana.com/docs/loki/latest.md): Logs").len(),1);
    }
}
