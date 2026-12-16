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
    let data = c.read_bytes(&segments, &query, MAX_RENDER_BYTES).await?;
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

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const PDF_SIGNATURE: &[u8] = b"%PDF-";
const MAX_RENDER_BYTES: usize = 8 * 1024 * 1024;

struct RenderDimensions {
    width: u32,
    height: u32,
    scale: u32,
}

impl Variable {
    fn values(&self) -> &[String] {
        match self {
            Self::Single(value) => std::slice::from_ref(value),
            Self::Multiple(values) => values,
        }
    }
}

impl PanelImage {
    fn scaled_dimension_exceeds_limit(dimension: u32, scale: u32) -> bool {
        dimension
            .checked_mul(scale)
            .is_none_or(|pixels| pixels > 3000)
    }

    fn validate_render_dimensions(width: u32, height: u32, scale: u32) -> Result<(), HandError> {
        if !(1..=3).contains(&scale)
            || width == 0
            || height == 0
            || Self::scaled_dimension_exceeds_limit(width, scale)
            || Self::scaled_dimension_exceeds_limit(height, scale)
        {
            return Err(invalid(
                "render dimensions must be positive, <=3000 device pixels, scale 1..3",
            ));
        }
        Ok(())
    }

    fn dimensions(&self) -> Result<RenderDimensions, HandError> {
        uid(&self.dashboard_uid)?;
        let scale = self.scale.unwrap_or(1);
        let width = self
            .width
            .unwrap_or(if self.panel_id.is_some() { 1000 } else { 1200 });
        let height = self
            .height
            .unwrap_or(if self.panel_id.is_some() { 500 } else { 900 });
        Self::validate_render_dimensions(width, height, scale)?;
        Ok(RenderDimensions {
            width,
            height,
            scale,
        })
    }

    fn variables(&self) -> Result<Vec<(String, String)>, HandError> {
        if self.variables.len() > 32 {
            return Err(invalid("too many variables"));
        }
        let mut query = Vec::new();
        for (key, variable) in &self.variables {
            if !key.starts_with("var-") || key.len() > 128 {
                return Err(invalid("only var-* query keys allowed"));
            }
            let values = variable.values();
            if values.len() > 32 || values.iter().any(|value| value.len() > 1024) {
                return Err(invalid("variable limit exceeded"));
            }
            query.extend(values.iter().map(|value| (key.clone(), value.clone())));
        }
        Ok(query)
    }

    fn render_query(&self) -> Result<Vec<(String, String)>, HandError> {
        let dimensions = self.dimensions()?;
        let mut query = vec![
            ("width".into(), dimensions.width.to_string()),
            ("height".into(), dimensions.height.to_string()),
            ("scale".into(), dimensions.scale.to_string()),
            ("theme".into(), theme(self.theme.as_deref())?),
            ("kiosk".into(), "true".into()),
        ];
        if let Some(id) = self.panel_id {
            query.push(("panelId".into(), id.to_string()));
        }
        self.add_render_time(&mut query)?;
        query.extend(self.variables()?);
        Ok(query)
    }

    fn add_render_time(&self, query: &mut Vec<(String, String)>) -> Result<(), HandError> {
        if let Some(window) = &self.time_range {
            times(Some(&window.from), Some(&window.to), query)?;
        }
        Ok(())
    }

    fn route(&self) -> &'static str {
        if self.panel_id.is_some() {
            "d-solo"
        } else {
            "d"
        }
    }
}

fn timezone(value: Option<&str>) -> Result<Option<&str>, HandError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'+'))
    {
        return Err(invalid("invalid timezone"));
    }
    Ok(Some(value))
}

impl NotebookPdf {
    fn render_query(&self) -> Result<Vec<(String, String)>, HandError> {
        let mut query = vec![
            ("encoding".into(), "pdf".into()),
            ("theme".into(), theme(self.theme.as_deref())?),
        ];
        if self.from.is_some() || self.to.is_some() {
            times(self.from.as_deref(), self.to.as_deref(), &mut query)?;
        }
        if let Some(value) = timezone(self.time_zone.as_deref())? {
            query.extend([
                ("timezone".into(), value.to_owned()),
                ("tz".into(), value.to_owned()),
            ]);
        }
        Ok(query)
    }
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn panel_image(&self, input: &PanelImage) -> Result<Vec<u8>, HandError> {
        let mut query = input.render_query()?;
        let client = self.client(&input.account_id).await?;
        query.push(("targetOrgId".into(), org(&client).await?));
        download(
            &client,
            &["render", input.route(), &input.dashboard_uid],
            &query,
            PNG_SIGNATURE,
        )
        .await
    }
    pub async fn notebook_pdf(&self, input: &NotebookPdf) -> Result<Vec<u8>, HandError> {
        let mut query = input.render_query()?;
        self.notebook(&NotebookGet {
            account_id: input.account_id.clone(),
            uid: input.uid.clone(),
        })
        .await?;
        let client = self.client(&input.account_id).await?;
        query.push(("targetOrgId".into(), org(&client).await?));
        download(
            &client,
            &["render", "notebooks", &input.uid, "render"],
            &query,
            PDF_SIGNATURE,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn panel() -> PanelImage {
        serde_json::from_value(json!({
            "account_id":"account","dashboardUid":"cpu",
            "scale":3,"width":1000,"height":1000,
        }))
        .unwrap()
    }

    #[test]
    fn bounded_render_dimensions_cover_scaled_device_pixels() {
        let mut input = panel();
        assert_eq!(input.route(), "d");
        assert!(input.dimensions().is_ok());
        input.width = Some(1001);
        assert!(input.dimensions().is_err());
        input.width = Some(u32::MAX);
        assert!(input.dimensions().is_err());
        input.width = Some(1000);
        input.panel_id = Some(1);
        assert_eq!(input.route(), "d-solo");
    }

    #[test]
    fn render_variables_are_only_bounded_scoped_query_keys() {
        let mut input = panel();
        input.variables.insert(
            "var-ds".into(),
            Variable::Multiple(vec!["production".into(), "staging".into()]),
        );
        assert_eq!(input.variables().unwrap().len(), 2);
        input
            .variables
            .insert("targetOrgId".into(), Variable::Single("1".into()));
        assert!(input.render_query().is_err());
    }

    #[test]
    fn notebook_timezone_and_theme_are_explicitly_bounded() {
        assert_eq!(
            timezone(Some("Europe/Amsterdam")).unwrap(),
            Some("Europe/Amsterdam")
        );
        assert!(timezone(Some("../Paris?next=1")).is_err());
        assert!(theme(Some("dark")).is_ok());
        assert!(theme(Some("unexpected")).is_err());
    }
}
