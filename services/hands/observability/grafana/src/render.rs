//! Bounded renderer reads, with no arbitrary render URLs or organization switching.
use crate::{
    cloud::range,
    grafana::{GrafanaApi, invalid, uid},
    notebooks::NotebookGet,
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp, http::ApiSegment};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenderRange {
    from: String,
    to: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Variable {
    Single(String),
    Multiple(Vec<String>),
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelImage {
    #[serde(rename = "account_id")]
    pub account_id: String,
    dashboard_uid: String,
    panel_id: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    scale: Option<u32>,
    theme: Option<String>,
    time_range: Option<RenderRange>,
    #[serde(default)]
    variables: BTreeMap<String, Variable>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotebookPdf {
    #[serde(rename = "account_id")]
    pub account_id: String,
    uid: String,
    from: Option<String>,
    to: Option<String>,
    time_zone: Option<String>,
    theme: Option<String>,
}
async fn org(c: &JsonHttp) -> Result<String, HandError> {
    let v = c.json(Method::GET, &["api", "org"], &[], None).await?;
    let id = v["id"]
        .as_u64()
        .filter(|v| *v > 0)
        .ok_or(HandError::InvalidResponse)?;
    Ok(id.to_string())
}
fn theme(t: Option<&str>) -> Result<String, HandError> {
    let t = t.unwrap_or("dark");
    if !matches!(t, "dark" | "light") {
        return Err(invalid("theme must be dark or light"));
    }
    Ok(t.to_owned())
}
async fn download(
    c: &JsonHttp,
    path: &[&str],
    q: &[(String, String)],
    magic: &[u8],
) -> Result<Vec<u8>, HandError> {
    let segments = path
        .iter()
        .map(|s| ApiSegment::Literal(s))
        .collect::<Vec<_>>();
    let query = q
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect::<Vec<_>>();
    let data = c.read_bytes(&segments, &query, 8 * 1024 * 1024).await?;
    if !data.starts_with(magic) {
        return Err(HandError::InvalidResponse);
    }
    Ok(data)
}
fn times(
    from: Option<&str>,
    to: Option<&str>,
    q: &mut Vec<(String, String)>,
) -> Result<(), HandError> {
    let (a, b) = range(from, to)?;
    q.extend([("from".into(), a.to_string()), ("to".into(), b.to_string())]);
    Ok(())
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn panel_image(&self, p: &PanelImage) -> Result<Vec<u8>, HandError> {
        uid(&p.dashboard_uid)?;
        let scale = p.scale.unwrap_or(1);
        let width = p
            .width
            .unwrap_or(if p.panel_id.is_some() { 1000 } else { 1200 });
        let height = p
            .height
            .unwrap_or(if p.panel_id.is_some() { 500 } else { 900 });
        if !(1..=3).contains(&scale)
            || width == 0
            || height == 0
            || width > 3000 / scale
            || height > 3000 / scale
        {
            return Err(invalid(
                "render dimensions must be positive, <=3000 device pixels, scale 1..3",
            ));
        }
        let c = self.client(&p.account_id).await?;
        let mut q = vec![
            ("width".into(), width.to_string()),
            ("height".into(), height.to_string()),
            ("scale".into(), scale.to_string()),
            ("theme".into(), theme(p.theme.as_deref())?),
            ("kiosk".into(), "true".into()),
            ("targetOrgId".into(), org(&c).await?),
        ];
        let path = if let Some(id) = p.panel_id {
            q.push(("panelId".into(), id.to_string()));
            "d-solo"
        } else {
            "d"
        };
        if let Some(t) = &p.time_range {
            times(Some(&t.from), Some(&t.to), &mut q)?;
        }
        if p.variables.len() > 32 {
            return Err(invalid("too many variables"));
        }
        for (k, v) in &p.variables {
            if !k.starts_with("var-") || k.len() > 128 {
                return Err(invalid("only var-* query keys allowed"));
            }
            let vals = match v {
                Variable::Single(s) => std::slice::from_ref(s),
                Variable::Multiple(v) => v.as_slice(),
            };
            if vals.len() > 32 || vals.iter().any(|v| v.len() > 1024) {
                return Err(invalid("variable limit exceeded"));
            }
            q.extend(vals.iter().map(|v| (k.clone(), v.clone())));
        }
        download(
            &c,
            &["render", path, &p.dashboard_uid],
            &q,
            b"\x89PNG\r\n\x1a\n",
        )
        .await
    }
    pub async fn notebook_pdf(&self, p: &NotebookPdf) -> Result<Vec<u8>, HandError> {
        self.notebook(&NotebookGet {
            account_id: p.account_id.clone(),
            uid: p.uid.clone(),
        })
        .await?;
        let c = self.client(&p.account_id).await?;
        let mut q = vec![
            ("encoding".into(), "pdf".into()),
            ("theme".into(), theme(p.theme.as_deref())?),
            ("targetOrgId".into(), org(&c).await?),
        ];
        if p.from.is_some() || p.to.is_some() {
            times(p.from.as_deref(), p.to.as_deref(), &mut q)?;
        }
        if let Some(t) = &p.time_zone {
            if t.is_empty()
                || t.len() > 128
                || !t
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
            {
                return Err(invalid("invalid timezone"));
            }
            q.extend([("timezone".into(), t.clone()), ("tz".into(), t.clone())]);
        }
        download(&c, &["render", "notebooks", &p.uid, "render"], &q, b"%PDF-").await
    }
}
