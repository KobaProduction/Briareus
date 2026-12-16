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
fn canonical_docs_url(raw: &str) -> Result<Url, HandError> {
    let url = Url::parse(raw).map_err(|_| invalid("invalid Grafana docs URL"))?;
    if url.scheme() != "https"
        || url.host_str() != Some("grafana.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().starts_with("/docs/")
    {
        return Err(invalid(
            "only canonical https://grafana.com/docs/ URLs are allowed",
        ));
    }
    Ok(url)
}

fn docs_path_segments(path: &str) -> Result<Vec<String>, HandError> {
    let parts = path
        .trim_end_matches('/')
        .trim_start_matches('/')
        .split('/')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if parts.len() < 2
        || parts.len() > 30
        || parts
            .iter()
            .any(|part| part.is_empty() || part.len() > 256 || part.contains('%'))
    {
        return Err(invalid("invalid documentation path"));
    }
    Ok(parts)
}

fn docs_product_heading(line: &str) -> Option<String> {
    line.strip_prefix("## ").map(|heading| {
        heading
            .trim_end_matches(" documentation")
            .trim_end_matches(" Documentation")
            .to_owned()
    })
}

fn docs_index_entry(line: &str, product: &str) -> Option<Entry> {
    let (title, rest) = line.strip_prefix("- [")?.split_once("](")?;
    let (url, description) = rest.split_once(')')?;
    path(url).ok()?;
    Some(Entry {
        title: title.to_owned(),
        url: url.to_owned(),
        description: description.trim_start_matches(':').trim().to_owned(),
        product: product.to_owned(),
    })
}

fn product_counts(entries: &[Entry]) -> Vec<Value> {
    let mut products = BTreeMap::new();
    for entry in entries {
        *products.entry(&entry.product).or_insert(0usize) += 1;
    }
    products
        .into_iter()
        .map(|(name, count)| {
            json!({
                "name":name, "count":count,
            })
        })
        .collect()
}

fn score_doc_entry(
    entry: &Entry,
    tokens: &BTreeSet<String>,
    query: &str,
    product_filter: &str,
) -> Option<usize> {
    if !product_filter.is_empty() && !entry.product.to_lowercase().contains(product_filter) {
        return None;
    }
    let title = words(&entry.title);
    let description = words(&entry.description);
    let score = tokens
        .iter()
        .map(|token| {
            usize::from(title.contains(token)) * 3 + usize::from(description.contains(token))
        })
        .sum::<usize>();
    (score > 0).then_some(score + usize::from(entry.title.to_lowercase().contains(query)) * 5)
}

fn outline_result(url: &str, headings: &[Heading]) -> Value {
    json!({
        "url":url,
        "headings":headings.iter().take(500).map(|heading| json!({
            "level":heading.level, "text":heading.text, "line":heading.line+1,
        })).collect::<Vec<_>>(),
        "truncated":headings.len() > 500,
    })
}

fn section_bounds(
    headings: &[Heading],
    section: &str,
    total_lines: usize,
) -> Result<(usize, usize), HandError> {
    if section.is_empty() {
        return Ok((0, total_lines));
    }
    let heading = headings
        .iter()
        .find(|heading| heading.text.eq_ignore_ascii_case(section))
        .ok_or_else(|| invalid("section not found; request outline_only"))?;
    let end = headings
        .iter()
        .find(|next| next.line > heading.line && next.level <= heading.level)
        .map_or(total_lines, |next| next.line);
    Ok((heading.line, end))
}

fn section_range(
    headings: &[Heading],
    input: &DocsGet,
    total_lines: usize,
    maximum: usize,
) -> Result<(usize, usize), HandError> {
    let (base, boundary) = section_bounds(headings, &input.section, total_lines)?;
    let start = base.saturating_add(input.offset.unwrap_or(0)).min(boundary);
    Ok((start, boundary.min(start.saturating_add(maximum))))
}

fn bounded_excerpt(lines: &[&str], start: usize, end: usize, maximum: usize) -> (String, usize) {
    let mut content = String::new();
    let mut returned = 0;
    for line in &lines[start..end.min(start.saturating_add(maximum))] {
        if content.len() + line.len() + 1 > 64 * 1024 {
            break;
        }
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(line);
        returned += 1;
    }
    (content, returned)
}

fn path(raw: &str) -> Result<Vec<String>, HandError> {
    let url = canonical_docs_url(raw)?;
    let mut parts = docs_path_segments(url.path())?;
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
fn index(source: &str) -> Vec<Entry> {
    let mut product = String::new();
    let mut entries = Vec::new();
    for line in source.trim_start_matches('\u{feff}').lines() {
        if let Some(heading) = docs_product_heading(line) {
            product = heading;
            continue;
        }
        if product.is_empty()
            || matches!(product.as_str(), "Documentation home" | "Copyright notice")
        {
            continue;
        }
        if let Some(entry) = docs_index_entry(line, &product) {
            entries.push(entry);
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
fn ranked_doc_entries<'a>(entries: &'a [Entry], input: &DocsSearch) -> Vec<(usize, &'a Entry)> {
    let tokens = words(&input.query);
    let query = input.query.to_lowercase();
    let filter = input.product.trim().to_lowercase();
    let mut scored = entries
        .iter()
        .filter_map(|entry| {
            score_doc_entry(entry, &tokens, &query, &filter).map(|score| (score, entry))
        })
        .collect::<Vec<_>>();
    scored.sort_by(|(left, a), (right, b)| right.cmp(left).then_with(|| a.title.cmp(&b.title)));
    scored
}

fn search(entries: &[Entry], input: &DocsSearch, limit: usize) -> Value {
    if input.query.trim().is_empty() {
        return json!({"products":product_counts(entries)});
    }
    let scored = ranked_doc_entries(entries, input);
    json!({
        "results":scored.into_iter().take(limit).map(|(_, entry)| json!({
            "title":entry.title, "url":entry.url,
            "description":entry.description, "product":entry.product,
        })).collect::<Vec<_>>(),
    })
}
#[derive(Clone)]
struct Heading {
    level: usize,
    text: String,
    line: usize,
}

fn trimmed_markdown_line(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    (line.len() - trimmed.len() <= 3).then_some(trimmed)
}

fn fence_marker(trimmed: &str) -> Option<(u8, usize)> {
    let bytes = trimmed.as_bytes();
    let marker = *bytes.first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let count = bytes.iter().take_while(|byte| **byte == marker).count();
    (count >= 3).then_some((marker, count))
}

fn update_fence(fence: &mut Option<(u8, usize)>, trimmed: &str) -> bool {
    let Some((marker, count)) = fence_marker(trimmed) else {
        return false;
    };
    match *fence {
        Some((active, minimum))
            if active == marker && count >= minimum && trimmed[count..].trim().is_empty() =>
        {
            *fence = None
        }
        None => *fence = Some((marker, count)),
        _ => {}
    }
    true
}

fn markdown_heading(trimmed: &str, line: usize) -> Option<Heading> {
    let bytes = trimmed.as_bytes();
    let level = bytes.iter().take_while(|byte| **byte == b'#').count();
    if !(1..=6).contains(&level) || bytes.get(level) != Some(&b' ') {
        return None;
    }
    let text = trimmed[level + 1..].trim().trim_end_matches('#').trim();
    (!text.is_empty()).then(|| Heading {
        level,
        text: text.to_owned(),
        line,
    })
}

fn headings(lines: &[&str]) -> Vec<Heading> {
    let mut result = Vec::new();
    let mut fence = None;
    for (index, line) in lines.iter().enumerate() {
        let Some(trimmed) = trimmed_markdown_line(line) else {
            continue;
        };
        if update_fence(&mut fence, trimmed) || fence.is_some() {
            continue;
        }
        if let Some(heading) = markdown_heading(trimmed, index) {
            result.push(heading);
        }
    }
    result
}
fn excerpt(source: &str, input: &DocsGet, maximum: usize) -> Result<Value, HandError> {
    let lines = source.lines().collect::<Vec<_>>();
    let headings = headings(&lines);
    if input.outline_only {
        return Ok(outline_result(&input.url, &headings));
    }
    let (start, end) = section_range(&headings, input, lines.len(), maximum)?;
    let (content, returned) = bounded_excerpt(&lines, start, end, maximum);
    Ok(json!({
        "url":input.url, "content":content, "total_lines":lines.len(),
        "returned_range":[start+1,start+returned],
        "truncated":start+returned<end,
    }))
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

    fn heading_fixture_lines() -> Vec<&'static str> {
        vec![
            "# Visible",
            "~~~",
            "## Hidden",
            "```",
            "### Still hidden",
            "~~~",
            "  #### Nested",
            "    # Too indented",
        ]
    }

    fn heading_texts(headings: &[Heading]) -> Vec<&str> {
        headings
            .iter()
            .map(|heading| heading.text.as_str())
            .collect()
    }

    #[test]
    fn heading_parser_tracks_tilde_fences_and_indentation() {
        let outline = headings(&heading_fixture_lines());
        assert_eq!(heading_texts(&outline), vec!["Visible", "Nested"]);
        assert_eq!(outline[1].level, 4);
    }

    #[test]
    fn docs_allowlist_and_outline() {
        assert!(path("https://grafana.com/docs/loki/latest/").is_ok());
        assert!(path("https://grafana.com.evil.test/docs/a").is_err());
        assert!(path("https://grafana.com/docs/%2e%2e/api/a").is_err());
        assert_eq!(headings(&["# A", "```", "# B", "```", "## C"]).len(), 2);
        assert_eq!(index("## Grafana Loki documentation\n- [Logs](https://grafana.com/docs/loki/latest.md): Logs").len(),1);
    }

    fn docs_get(section: &str, offset: usize) -> DocsGet {
        DocsGet {
            account_id: "grafana".into(),
            url: "https://grafana.com/docs/loki/latest/".into(),
            outline_only: false,
            section: section.into(),
            offset: Some(offset),
            limit: Some(20),
        }
    }

    fn section_heading_fixture() -> Vec<Heading> {
        vec![
            Heading {
                level: 1,
                text: "Root".into(),
                line: 0,
            },
            Heading {
                level: 2,
                text: "Section".into(),
                line: 5,
            },
            Heading {
                level: 2,
                text: "Next".into(),
                line: 10,
            },
        ]
    }

    #[test]
    fn section_ranges_respect_heading_boundaries_and_offsets() {
        let headings = section_heading_fixture();
        assert_eq!(
            section_range(&headings, &docs_get("Section", 2), 15, 20).unwrap(),
            (7, 10)
        );
        assert_eq!(
            section_range(&headings, &docs_get("", 3), 15, 20).unwrap(),
            (3, 15)
        );
    }

    fn search_fixture_entry(title: &str, url: &str, description: &str, product: &str) -> Entry {
        Entry {
            title: title.into(),
            url: url.into(),
            description: description.into(),
            product: product.into(),
        }
    }

    fn search_fixture_entries() -> Vec<Entry> {
        vec![
            search_fixture_entry(
                "Loki logs",
                "https://grafana.com/docs/loki/latest/",
                "Query log streams",
                "Loki",
            ),
            search_fixture_entry(
                "Tempo traces",
                "https://grafana.com/docs/tempo/latest/",
                "Trace search",
                "Tempo",
            ),
        ]
    }

    fn search_fixture_input() -> DocsSearch {
        DocsSearch {
            account_id: "grafana".into(),
            query: "loki".into(),
            product: "loki".into(),
            limit: Some(5),
        }
    }

    #[test]
    fn documentation_search_ranks_titles_and_filters_products() {
        let results = search(&search_fixture_entries(), &search_fixture_input(), 5);
        assert_eq!(results["results"][0]["title"], "Loki logs");
        assert_eq!(results["results"].as_array().unwrap().len(), 1);
    }
}
