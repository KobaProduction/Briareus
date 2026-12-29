//! Build configured brand assets and deliver the frontend service inventory.
use super::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Write,
    process::{Command, Stdio},
};
fn config(path: &Path) -> Result<(PathBuf, Value)> {
    let path = fs::canonicalize(path)?;
    let data: Value = serde_json::from_slice(&fs::read(&path)?)?;
    ensure!(data.is_object(), "Brand config must be a JSON object");
    Ok((path.parent().unwrap().to_path_buf(), data))
}

pub fn sync_frontend_services(config_path: &Path, check: bool) -> Result<usize> {
    let (base, data) = config(config_path)?;
    let (source, dest, expected) = frontend_services(&base, &data)?;
    if !check {
        fs::create_dir_all(&dest)?;
    }
    for name in &expected {
        sync_service(&source, &dest, name, check)?;
    }
    ensure!(
        expected == svg_inventory(&dest)?,
        "Unexpected frontend service logo inventory"
    );
    println!(
        "Frontend service logos: {} ({})",
        expected.len(),
        if check { "verified" } else { "synced" }
    );
    Ok(expected.len())
}

type FrontendLogoSync = (PathBuf, PathBuf, BTreeSet<String>);

fn frontend_services(base: &Path, config: &Value) -> Result<FrontendLogoSync> {
    let dest = base.join(
        config["frontendServices"]
            .as_str()
            .context("Missing frontendServices")?,
    );
    let source = base.join(
        config["output"]
            .as_str()
            .context("Missing brand output path")?,
    );
    let names = brand_section(config, "services", "Missing brand services")?;
    let expected = names.keys().map(|name| format!("{name}.svg")).collect();
    Ok((source, dest, expected))
}

fn sync_service(source: &Path, dest: &Path, name: &str, check: bool) -> Result<()> {
    let source = source.join(name);
    let target = dest.join(name);
    read_svg(&source)?;
    if check {
        ensure!(
            target.is_file() && fs::read(&source)? == fs::read(&target)?,
            "Stale frontend service logo: {name}"
        );
    } else {
        ensure!(
            !target.is_symlink(),
            "Frontend destination cannot be a symlink"
        );
        fs::copy(source, target)?;
    }
    Ok(())
}

fn svg_inventory(directory: &Path) -> Result<BTreeSet<String>> {
    if !directory.is_dir() {
        return Ok(BTreeSet::new());
    }
    Ok(fs::read_dir(directory)?
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "svg"))
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect())
}

fn overlay(settings: &Value, base: &Path, target: &mut Element) -> Result<()> {
    let badge_path = settings["source"]
        .as_str()
        .context("Overlay source missing")?;
    let mut badge = read_svg(&base.join(badge_path))?;
    namespace_ids(&mut badge, "badge")?;
    set_badge_coordinates(&mut badge, settings)?;
    let insert_at = target
        .children
        .iter()
        .position(
            |node| matches!(node, XMLNode::Element(e) if attr(e, "id") == Some("frame-foreground")),
        )
        .unwrap_or(target.children.len());
    target.children.insert(insert_at, XMLNode::Element(badge));
    Ok(())
}

fn set_badge_coordinates(badge: &mut Element, settings: &Value) -> Result<()> {
    for key in ["x", "y", "width", "height"] {
        let coordinate = settings[key]
            .as_f64()
            .context("Overlay coordinate missing")?;
        set(badge, key, coordinate.to_string());
    }
    Ok(())
}

fn adjust(root: &mut Element, settings: &Value) -> Result<()> {
    if let Some(box_value) = settings["viewBox"].as_str() {
        set(root, "viewBox", box_value);
        view_box(root)?;
    }
    apply_symbol_settings(root, settings);
    Ok(())
}

fn apply_symbol_settings(element: &mut Element, settings: &Value) {
    apply_symbol_attributes(element, settings);
    element.children.retain(|child| {
        child
            .as_element()
            .is_none_or(|child| !is_removed(child, settings))
    });
    for child in element
        .children
        .iter_mut()
        .filter_map(XMLNode::as_mut_element)
    {
        apply_symbol_settings(child, settings);
    }
}

fn apply_symbol_attributes(element: &mut Element, settings: &Value) {
    if settings["removeFilters"] == true {
        element.attributes.remove("filter");
    }
    if let Some(fill) = attr(element, "fill")
        && let Some(replacement) = settings["fills"][fill].as_str()
    {
        set(element, "fill", replacement);
    }
}

fn is_removed(child: &Element, settings: &Value) -> bool {
    listed(&settings["removeTags"], Some(child.name.as_str()))
        || attr(child, "class")
            .unwrap_or("")
            .split_whitespace()
            .any(|class| listed(&settings["removeClasses"], Some(class)))
        || (child.name == "path" && listed(&settings["removePaths"], attr(child, "d")))
}

fn listed(values: &Value, candidate: Option<&str>) -> bool {
    values
        .as_array()
        .is_some_and(|values| values.iter().any(|value| value.as_str() == candidate))
}

fn slot_from(value: &Value) -> Result<[f64; 4]> {
    let values = value.as_array().context("Frame slot must be array")?;
    ensure!(values.len() == 4, "Frame slot requires 4 numbers");
    let mut slot = [0f64; 4];
    for (i, v) in values.iter().enumerate() {
        slot[i] = v.as_f64().context("Frame slot requires numbers")?;
    }
    Ok(slot)
}

fn render_upload_pngs(
    repository: &Path,
    config: &Value,
    base: &Path,
    jobs: Vec<Value>,
) -> Result<()> {
    let request = json!({"png":config["png"], "jobs":jobs, "base":base});
    let mut child = Command::new("node")
        .arg(repository.join("scripts/brand/render.mjs"))
        .current_dir(repository)
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("Missing Node stdin")?
        .write_all(serde_json::to_string(&request)?.as_bytes())?;
    ensure!(child.wait()?.success(), "Native brand PNG renderer failed");
    Ok(())
}

fn write_frontend_logo(base: &Path, config: &Value) -> Result<()> {
    if let Some(name) = config["frontendLogo"].as_str() {
        let target = base.join(name);
        fs::create_dir_all(target.parent().context("Missing frontend logo parent")?)?;
        ensure!(
            !target.is_symlink(),
            "Frontend logo output must not be a symlink"
        );
        fs::copy(base.join("base/briareus.svg"), &target)?;
        println!("Frontend logo: {}", target.display());
    }
    Ok(())
}

fn write_frontend_favicon(base: &Path, config: &Value) -> Result<()> {
    let Some(favicon) = config["frontendFavicon"].as_object() else {
        return Ok(());
    };
    let output = base.join(
        favicon["output"]
            .as_str()
            .context("Missing favicon output")?,
    );
    let mut source = read_svg(&base.join("base/briareus.svg"))?;
    let view_box = favicon["viewBox"]
        .as_str()
        .context("Missing favicon viewBox")?;
    set(&mut source, "viewBox", view_box);
    set(&mut source, "width", "32");
    set(&mut source, "height", "32");
    write_svg(&source, &output)?;
    println!("Frontend favicon: {}", output.display());
    Ok(())
}

fn apply_frame_overlay(target: &Path, service: &Value, base: &Path) -> Result<()> {
    if let Some(settings) = service.get("overlay")
        && settings["coordinateSpace"].as_str() == Some("frame")
    {
        let mut built = read_svg(target)?;
        overlay(settings, base, &mut built)?;
        write_svg(&built, target)?;
    }
    Ok(())
}

pub fn build_all(config_path: &Path) -> Result<()> {
    let (base, config) = config(config_path)?;
    let jobs = build_svg_assets(&base, &config)?;
    render_upload_pngs(&root(), &config, &base, jobs)?;
    if config.get("frontendServices").is_some() {
        sync_frontend_services(config_path, false)?;
    }
    write_frontend_logo(&base, &config)?;
    write_frontend_favicon(&base, &config)
}

pub(super) fn build_svg_assets(base: &Path, config: &Value) -> Result<Vec<Value>> {
    let services = brand_section(config, "services", "Missing brand services")?;
    let themes = brand_section(config, "themes", "Missing brand themes")?;
    let output = base.join(config["output"].as_str().context("Missing brand output")?);
    fs::create_dir_all(&output)?;
    let build = BrandBuild {
        base,
        default_slot: &config["slot"],
        output,
    };
    let mut jobs = Vec::new();
    for (name, service) in services {
        for (theme, palette) in themes {
            jobs.push(build.make_icon(name, service, theme, palette)?);
        }
    }
    Ok(jobs)
}

fn brand_section<'a>(
    config: &'a Value,
    key: &str,
    error: &'static str,
) -> Result<&'a serde_json::Map<String, Value>> {
    config[key].as_object().context(error)
}

struct BrandBuild<'a> {
    base: &'a Path,
    default_slot: &'a Value,
    output: PathBuf,
}

impl BrandBuild<'_> {
    fn make_icon(
        &self,
        name: &str,
        service: &Value,
        theme: &str,
        palette: &Value,
    ) -> Result<Value> {
        let source = self.base.join(svg_source(service, theme)?);
        let symbol = load_symbol(&source, service, self.base)?;
        let target = self.output.join(format!("{name}.svg"));
        let slot = slot_from(service.get("slot").unwrap_or(self.default_slot))?;
        let frame = self
            .base
            .join(palette["frame"].as_str().context("Missing theme frame")?);
        let options = ComposeOptions {
            frame_path: Some(&frame),
            ..theme_options(service, theme, palette, slot, symbol)
        };
        compose(&source, &target, options)?;
        apply_frame_overlay(&target, service, self.base)?;
        Ok(json!({"svg":target,"png":target.with_extension("png")}))
    }
}

fn theme_options<'a>(
    service: &Value,
    theme: &'a str,
    palette: &'a Value,
    slot: [f64; 4],
    symbol: Element,
) -> ComposeOptions<'a> {
    let color = if service["currentColor"] == true {
        palette["symbolColor"].as_str()
    } else {
        None
    };
    ComposeOptions {
        theme,
        scale: service["scale"].as_f64().unwrap_or(1.0),
        frame_path: None,
        slot: Some(slot),
        color,
        prepared: Some(symbol),
    }
}

fn svg_source<'a>(service: &'a Value, theme: &str) -> Result<&'a str> {
    if let Some(source) = service["source"].as_str() {
        return Ok(source);
    }
    service["source"][theme]
        .as_str()
        .context("Missing per-theme source")
}

fn load_symbol(source: &Path, service: &Value, base: &Path) -> Result<Element> {
    let mut symbol = read_svg(source)?;
    adjust(&mut symbol, service)?;
    if let Some(settings) = service.get("overlay")
        && settings["coordinateSpace"].as_str().unwrap_or("source") == "source"
    {
        overlay(settings, base, &mut symbol)?;
    }
    Ok(symbol)
}
