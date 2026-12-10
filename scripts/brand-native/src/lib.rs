//! Native, self-contained SVG service branding and asset delivery.
//! The existing Node.js renderer remains the sole PNG rasterizer.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use xmltree::{Element, EmitterConfig, XMLNode};

const SVG: &str = "http://www.w3.org/2000/svg";
const SLOT: [f64; 4] = [262.0, 262.0, 500.0, 500.0];

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}
pub fn brand() -> PathBuf {
    root().join("assets/brand")
}

fn descendants<'a>(element: &'a Element, output: &mut Vec<&'a Element>) {
    output.push(element);
    for child in &element.children {
        if let XMLNode::Element(element) = child {
            descendants(element, output);
        }
    }
}

fn each_mut(element: &mut Element, f: &mut impl FnMut(&mut Element)) {
    f(element);
    for child in &mut element.children {
        if let XMLNode::Element(element) = child {
            each_mut(element, f);
        }
    }
}

fn attr<'a>(element: &'a Element, key: &str) -> Option<&'a str> {
    element.attributes.get(key).map(String::as_str)
}
fn set(element: &mut Element, key: &str, value: impl Into<String>) {
    element.attributes.insert(key.to_owned(), value.into());
}
fn all_svg_elements(root: &Element) -> Vec<&Element> {
    let mut result = Vec::new();
    descendants(root, &mut result);
    result
}

fn read_svg(path: &Path) -> Result<Element> {
    let text = fs::read_to_string(path).with_context(|| format!("Read SVG {}", path.display()))?;
    let upper = text.to_ascii_uppercase();
    ensure!(
        !upper.contains("<!DOCTYPE") && !upper.contains("<!ENTITY"),
        "SVG must not contain a document type or entity declarations"
    );
    let root = Element::parse(text.as_bytes())
        .with_context(|| format!("Invalid SVG {}", path.display()))?;
    ensure!(
        root.name == "svg" && root.namespace.as_deref() == Some(SVG),
        "Expected an SVG root with the SVG namespace"
    );
    validate_references(&root)?;
    Ok(root)
}

fn validate_references(root: &Element) -> Result<()> {
    let regex = Regex::new(r"(?i)url\(([^)]+)\)")?;
    for element in all_svg_elements(root) {
        let lower = element.name.to_ascii_lowercase();
        ensure!(
            !["script", "foreignobject", "image"].contains(&lower.as_str()),
            "SVG must use vector elements, not {lower}"
        );
        let mut content = element
            .attributes
            .values()
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        for (key, value) in &element.attributes {
            if key.rsplit(':').next() == Some("href") {
                ensure!(
                    value.starts_with('#'),
                    "SVG references must be local fragments"
                );
            }
        }
        if lower == "style" {
            for node in &element.children {
                match node {
                    XMLNode::Text(s) | XMLNode::CData(s) => content.push_str(s),
                    _ => {}
                }
            }
        }
        ensure!(
            !content.to_ascii_lowercase().contains("@import"),
            "SVG must be self-contained"
        );
        for match_ in regex.captures_iter(&content) {
            let resource = match_[1].trim().trim_matches(['"', '\'']);
            ensure!(
                resource.starts_with('#'),
                "SVG external resources are unsupported"
            );
        }
    }
    Ok(())
}

pub fn view_box(root: &Element) -> Result<String> {
    let raw = attr(root, "viewBox").map(str::to_owned).unwrap_or_else(|| {
        format!(
            "0 0 {} {}",
            attr(root, "width").unwrap_or("").trim_end_matches("px"),
            attr(root, "height").unwrap_or("").trim_end_matches("px")
        )
    });
    let numbers: Vec<f64> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::parse::<f64>)
        .collect::<Result<Vec<_>, _>>()
        .context("SVG needs a numeric viewBox or width/height in pixels")?;
    ensure!(
        numbers.len() == 4 && numbers.iter().all(|n| n.is_finite()),
        "SVG viewBox must contain four finite numbers"
    );
    ensure!(
        numbers[2] > 0.0 && numbers[3] > 0.0,
        "SVG viewBox width and height must be positive"
    );
    Ok(numbers
        .iter()
        .map(|n| format!("{n}"))
        .collect::<Vec<_>>()
        .join(" "))
}

fn rewrite_ref(value: &str, old: &str, new: &str) -> String {
    let needle = format!("#{old}");
    let mut output = String::new();
    let mut remaining = value;
    while let Some(pos) = remaining.find(&needle) {
        output.push_str(&remaining[..pos]);
        let after = &remaining[pos + needle.len()..];
        let boundary = after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && !['_', '.', '-'].contains(&c));
        if boundary {
            output.push('#');
            output.push_str(new);
        } else {
            output.push_str(&needle);
        }
        remaining = after;
    }
    output.push_str(remaining);
    output
}

fn namespace_ids(root: &mut Element, prefix: &str) -> Result<()> {
    let mut ids = BTreeMap::<String, String>::new();
    for element in all_svg_elements(root) {
        if let Some(id) = attr(element, "id") {
            ensure!(!ids.contains_key(id), "SVG contains duplicate id: {id}");
            ids.insert(id.to_owned(), format!("{prefix}-{id}"));
        }
    }
    each_mut(root, &mut |element| {
        for (key, value) in &mut element.attributes {
            if key == "id" {
                if let Some(new) = ids.get(value) {
                    *value = new.clone();
                }
            } else if key == "aria-labelledby" || key == "aria-describedby" {
                *value = value
                    .split_whitespace()
                    .map(|token| ids.get(token).map_or(token, String::as_str))
                    .collect::<Vec<_>>()
                    .join(" ");
            } else {
                for (old, new) in &ids {
                    *value = rewrite_ref(value, old, new);
                }
            }
        }
        if element.name == "style" {
            for node in &mut element.children {
                if let XMLNode::Text(text) | XMLNode::CData(text) = node {
                    for (old, new) in &ids {
                        *text = rewrite_ref(text, old, new);
                    }
                }
            }
        }
    });
    Ok(())
}

fn recolor(root: &mut Element, theme: &str, structure: &[usize]) -> Result<()> {
    let (background, foreground) = match theme {
        "marble" => ("#E8E5DD", "#171A1D"),
        "bronze" => ("#E87516", "#0A1928"),
        _ => bail!("Unknown palette {theme}"),
    };
    each_mut(root, &mut |element| match attr(element, "id") {
        Some("marble" | "stone-background") => set(
            element,
            "fill",
            if structure.is_empty() {
                background
            } else {
                foreground
            },
        ),
        Some("emblem") => set(element, "fill", foreground),
        _ => {}
    });
    if !structure.is_empty() {
        let group = root
            .children
            .iter_mut()
            .filter_map(XMLNode::as_mut_element)
            .find(|elem| elem.name == "g")
            .context("Expected the master geometry group")?;
        let source = group
            .children
            .iter()
            .filter_map(XMLNode::as_element)
            .find(|elem| elem.name == "path" && attr(elem, "id") == Some("emblem"))
            .context("Expected the master emblem path")?;
        let path = attr(source, "d").unwrap_or("");
        let contours = path
            .split("M ")
            .filter(|s| !s.trim().is_empty())
            .enumerate()
            .filter_map(|(i, part)| {
                if structure.contains(&i) {
                    None
                } else {
                    Some(format!("M {part}"))
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let mut body = Element::new("path");
        set(&mut body, "id", "body-color");
        set(&mut body, "fill", background);
        set(&mut body, "d", contours);
        group.children.push(XMLNode::Element(body));
    }
    Ok(())
}

fn write_svg(root: &Element, output: &Path) -> Result<()> {
    fs::create_dir_all(output.parent().context("SVG output has no parent")?)?;
    let mut bytes = Vec::new();
    root.write_with_config(
        &mut bytes,
        EmitterConfig::new()
            .perform_indent(false)
            .write_document_declaration(true),
    )?;
    // The entire SVG is already validated. Never write into a symlink.
    ensure!(!output.is_symlink(), "SVG output must not be a symlink");
    let xml = String::from_utf8(bytes)?;
    let normalized = xml
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(output, normalized)?;
    Ok(())
}

pub fn export_palettes(destination: &Path) -> Result<()> {
    for (name, structure) in [
        ("briareus", &[0usize, 7, 8][..]),
        ("frame", &[0usize, 13][..]),
    ] {
        let mut master = read_svg(&destination.join(format!("base/{name}-marble.svg")))?;
        recolor(&mut master, "bronze", structure)?;
        write_svg(&master, &destination.join(format!("base/{name}.svg")))?;
    }
    Ok(())
}

pub struct ComposeOptions<'a> {
    pub theme: &'a str,
    pub scale: f64,
    pub frame_path: Option<&'a Path>,
    pub slot: Option<[f64; 4]>,
    pub color: Option<&'a str>,
    pub prepared: Option<Element>,
}

impl Default for ComposeOptions<'_> {
    fn default() -> Self {
        Self {
            theme: "marble",
            scale: 1.0,
            frame_path: None,
            slot: None,
            color: None,
            prepared: None,
        }
    }
}

fn place_frame_foreground_last(root: &mut Element) -> Result<()> {
    let index = root
        .children
        .iter()
        .position(|node| matches!(node, XMLNode::Element(e) if e.name == "g"))
        .context("Missing Briareus frame group")?;
    let XMLNode::Element(mut frame) = root.children.remove(index) else {
        unreachable!("Frame group lookup returned a non-element");
    };
    let background_index = frame
        .children
        .iter()
        .position(|node| {
            matches!(node, XMLNode::Element(e)
            if attr(e, "id") == Some("frame-stone-background"))
        })
        .context("Missing Briareus background path")?;
    let background_path = frame.children.remove(background_index);
    let mut background = frame.clone();
    background.children = vec![background_path];
    set(&mut frame, "id", "frame-foreground");
    root.children.insert(index, XMLNode::Element(background));
    root.children.push(XMLNode::Element(frame));
    Ok(())
}

pub fn compose(icon: &Path, output: &Path, options: ComposeOptions<'_>) -> Result<()> {
    let ComposeOptions {
        theme,
        scale,
        frame_path,
        slot,
        color,
        prepared,
    } = options;
    ensure!(
        scale.is_finite() && scale > 0.0 && scale <= 1.25,
        "Scale must be greater than zero and no greater than 1.25"
    );
    let frame = frame_path.map(Path::to_path_buf).unwrap_or_else(|| {
        brand().join(if theme == "marble" {
            "base/frame-marble.svg"
        } else {
            "base/frame.svg"
        })
    });
    let icon_absolute = fs::canonicalize(icon).context("Source icon is unavailable")?;
    let frame_absolute = fs::canonicalize(&frame).context("Frame icon is unavailable")?;
    if let Ok(existing) = fs::canonicalize(output) {
        ensure!(
            existing != icon_absolute && existing != frame_absolute,
            "Output must not overwrite the input icon or frame"
        );
    }
    let mut root = read_svg(&frame)?;
    let mut symbol = if let Some(symbol) = prepared {
        symbol
    } else {
        read_svg(icon)?
    };
    if let Some(color) = color {
        set(&mut symbol, "color", color);
    }
    let box_value = view_box(&symbol)?;
    set(&mut symbol, "viewBox", box_value);
    namespace_ids(&mut root, "frame")?;
    namespace_ids(&mut symbol, "service")?;
    let [x, y, width, height] = slot.unwrap_or(SLOT);
    ensure!(
        [x, y, width, height].iter().all(|v| v.is_finite()) && width > 0.0 && height > 0.0,
        "Invalid finite frame slot"
    );
    set(
        &mut symbol,
        "x",
        format!("{}", x + width * (1.0 - scale) / 2.0),
    );
    set(
        &mut symbol,
        "y",
        format!("{}", y + height * (1.0 - scale) / 2.0),
    );
    set(&mut symbol, "width", format!("{}", width * scale));
    set(&mut symbol, "height", format!("{}", height * scale));
    set(&mut symbol, "preserveAspectRatio", "xMidYMid meet");
    set(&mut symbol, "overflow", "hidden");
    if attr(&symbol, "id").is_none() {
        set(&mut symbol, "id", "service-icon");
    }
    for node in &mut root.children {
        if let XMLNode::Element(element) = node
            && element.name == "title"
        {
            element.children = vec![XMLNode::Text(format!(
                "{} / Briareus",
                icon.file_stem().unwrap_or_default().to_string_lossy()
            ))];
            break;
        }
    }
    root.children.push(XMLNode::Element(symbol));
    place_frame_foreground_last(&mut root)?;
    write_svg(&root, output)?;
    Ok(())
}

fn config(path: &Path) -> Result<(PathBuf, Value)> {
    let path = fs::canonicalize(path)?;
    let data: Value = serde_json::from_slice(&fs::read(&path)?)?;
    ensure!(data.is_object(), "Brand config must be a JSON object");
    Ok((path.parent().unwrap().to_path_buf(), data))
}

pub fn sync_frontend_services(config_path: &Path, check: bool) -> Result<usize> {
    let (base, config) = config(config_path)?;
    let dest_name = config["frontendServices"]
        .as_str()
        .context("Missing frontendServices")?;
    let source_name = config["output"]
        .as_str()
        .context("Missing brand output path")?;
    let dest = base.join(dest_name);
    let source = base.join(source_name);
    let names = config["services"]
        .as_object()
        .context("Missing brand services")?;
    let expected: BTreeSet<String> = names.keys().map(|name| format!("{name}.svg")).collect();
    if !check {
        fs::create_dir_all(&dest)?;
    }
    for name in &expected {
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
    }
    let actual = if dest.is_dir() {
        fs::read_dir(&dest)?
            .filter_map(|entry| {
                entry.ok().and_then(|e| {
                    if e.path().extension().is_some_and(|ext| ext == "svg") {
                        Some(e.file_name().to_string_lossy().to_string())
                    } else {
                        None
                    }
                })
            })
            .collect::<BTreeSet<_>>()
    } else {
        BTreeSet::new()
    };
    ensure!(
        expected == actual,
        "Unexpected frontend service logo inventory"
    );
    println!(
        "Frontend service logos: {} ({})",
        expected.len(),
        if check { "verified" } else { "synced" }
    );
    Ok(expected.len())
}

fn overlay(source: &Path, settings: &Value, base: &Path, target: &mut Element) -> Result<()> {
    let badge_path = settings["source"]
        .as_str()
        .context("Overlay source missing")?;
    let mut badge = read_svg(&base.join(badge_path))?;
    namespace_ids(&mut badge, "badge")?;
    for key in ["x", "y", "width", "height"] {
        set(
            &mut badge,
            key,
            settings[key]
                .as_f64()
                .context("Overlay coordinate missing")?
                .to_string(),
        );
    }
    let insert_at = target.children.iter().position(
        |node| matches!(node, XMLNode::Element(e) if attr(e, "id") == Some("frame-foreground")),
    );
    if let Some(index) = insert_at {
        target.children.insert(index, XMLNode::Element(badge));
    } else {
        target.children.push(XMLNode::Element(badge));
    }
    let _ = source;
    Ok(())
}

fn adjust(root: &mut Element, settings: &Value) -> Result<()> {
    if let Some(box_value) = settings["viewBox"].as_str() {
        set(root, "viewBox", box_value);
        view_box(root)?;
    }
    fn visit(element: &mut Element, service: &Value) {
        if service["removeFilters"] == true {
            element.attributes.remove("filter");
        }
        if let Some(fill) = attr(element, "fill").map(str::to_owned)
            && let Some(replacement) = service["fills"][&fill].as_str()
        {
            set(element, "fill", replacement);
        }
        element.children.retain(|child| {
            let XMLNode::Element(child) = child else {
                return true;
            };
            if service["removeTags"].as_array().is_some_and(|tags| {
                tags.iter()
                    .any(|tag| tag.as_str() == Some(child.name.as_str()))
            }) {
                return false;
            }
            if service["removeClasses"].as_array().is_some_and(|classes| {
                attr(child, "class")
                    .unwrap_or("")
                    .split_whitespace()
                    .any(|class| classes.iter().any(|value| value.as_str() == Some(class)))
            }) {
                return false;
            }
            if child.name == "path"
                && service["removePaths"]
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(|p| p.as_str() == attr(child, "d")))
            {
                return false;
            }
            true
        });
        for child in &mut element.children {
            if let XMLNode::Element(child) = child {
                visit(child, service);
            }
        }
    }
    visit(root, settings);
    Ok(())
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
    if let Some(favicon) = config["frontendFavicon"].as_object() {
        let output = base.join(
            favicon["output"]
                .as_str()
                .context("Missing favicon output")?,
        );
        let mut source = read_svg(&base.join("base/briareus.svg"))?;
        set(
            &mut source,
            "viewBox",
            favicon["viewBox"]
                .as_str()
                .context("Missing favicon viewBox")?,
        );
        set(&mut source, "width", "32");
        set(&mut source, "height", "32");
        write_svg(&source, &output)?;
        println!("Frontend favicon: {}", output.display());
    }
    Ok(())
}

fn apply_frame_overlay(source: &Path, target: &Path, service: &Value, base: &Path) -> Result<()> {
    if let Some(settings) = service.get("overlay")
        && settings["coordinateSpace"].as_str() == Some("frame")
    {
        let mut built = read_svg(target)?;
        overlay(source, settings, base, &mut built)?;
        write_svg(&built, target)?;
    }
    Ok(())
}

pub fn build_all(config_path: &Path) -> Result<()> {
    let (base, config) = config(config_path)?;
    let root = root();
    let services = config["services"]
        .as_object()
        .context("Missing brand services")?;
    let themes = config["themes"]
        .as_object()
        .context("Missing brand themes")?;
    let output_dir = base.join(config["output"].as_str().context("Missing brand output")?);
    fs::create_dir_all(&output_dir)?;
    let mut jobs = Vec::new();
    for (name, service) in services {
        for (theme, palette) in themes {
            let source = if let Some(source) = service["source"].as_str() {
                source
            } else {
                service["source"][theme]
                    .as_str()
                    .context("Missing per-theme source")?
            };
            let source = base.join(source);
            let mut symbol = read_svg(&source)?;
            adjust(&mut symbol, service)?;
            if let Some(settings) = service.get("overlay")
                && settings["coordinateSpace"].as_str().unwrap_or("source") == "source"
            {
                overlay(&source, settings, &base, &mut symbol)?;
            }
            let target = output_dir.join(format!("{name}.svg"));
            let slot = if let Some(value) = service.get("slot") {
                slot_from(value)?
            } else {
                slot_from(&config["slot"])?
            };
            compose(
                &source,
                &target,
                ComposeOptions {
                    theme,
                    scale: service["scale"].as_f64().unwrap_or(1.0),
                    frame_path: Some(
                        &base.join(palette["frame"].as_str().context("Missing theme frame")?),
                    ),
                    slot: Some(slot),
                    color: if service["currentColor"] == true {
                        palette["symbolColor"].as_str()
                    } else {
                        None
                    },
                    prepared: Some(symbol),
                },
            )?;
            apply_frame_overlay(&source, &target, service, &base)?;
            jobs.push(json!({"svg":target,"png":target.with_extension("png")}));
        }
    }
    render_upload_pngs(&root, &config, &base, jobs)?;
    if config.get("frontendServices").is_some() {
        sync_frontend_services(config_path, false)?;
    }
    write_frontend_logo(&base, &config)?;
    write_frontend_favicon(&base, &config)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    const SYMBOL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" id="badge" viewBox="10 20 200 100"><title id="title">Provider</title><defs><linearGradient id="paint"><stop stop-color="#FC6D26"/></linearGradient><clipPath id="clip"><rect x="10" y="20" width="200" height="100"/></clipPath></defs><g id="icon" clip-path="url(#clip)"><path id="shape" fill="url(#paint)" d="M10 20h200v100z"/><use href="#shape"/></g></svg>"##;

    fn elements(root: &Element) -> Vec<&Element> {
        all_svg_elements(root)
    }
    #[test]
    fn frontend_assets_match_canonical_brand_without_writes() {
        let count = sync_frontend_services(&brand().join("build.json"), true).unwrap();
        assert_eq!(count, 14);
        let data: Value =
            serde_json::from_slice(&fs::read(brand().join("build.json")).unwrap()).unwrap();
        let catalog: Vec<Value> = serde_json::from_slice(
            &fs::read(
                root().join("shared/services/catalog/src/briareus_service_catalog/catalog.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let expected = data["services"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        let names = catalog
            .into_iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(expected, names);
        let icons = brand().join(data["output"].as_str().unwrap());
        for entry in fs::read_dir(&icons).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "png") {
                let bytes = fs::read(&path).unwrap();
                assert!(bytes.len() as u64 <= data["png"]["maxBytes"].as_u64().unwrap());
                assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
                let size = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
                assert_eq!(size, u32::from_be_bytes(bytes[20..24].try_into().unwrap()));
                assert_eq!(size, 256, "MCP upload icons must be full-resolution");
                assert!(
                    data["png"]["sizes"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(size))
                );
            }
        }
    }

    fn assert_colored_service(name: &str, data: &Value, provenance: &Value) {
        let filename = format!("{name}.svg");
        let source = brand().join(format!("sources/{filename}"));
        let hash = format!("{:x}", Sha256::digest(fs::read(source).unwrap()));
        assert_eq!(provenance[&filename]["sha256"], hash);
        assert_ne!(data["services"][name]["currentColor"], true);
        let rendered = read_svg(&brand().join(format!("services/{filename}"))).unwrap();
        let symbol = elements(&rendered)
            .into_iter()
            .find(|e| e.name == "svg" && attr(e, "id").is_some_and(|id| id.starts_with("service-")))
            .unwrap();
        assert_eq!(attr(symbol, "color"), None);
        assert_eq!(attr(symbol, "viewBox"), Some("4 4 56 56"));
        let fills = elements(symbol)
            .into_iter()
            .filter_map(|e| attr(e, "fill"))
            .filter(|value| value.starts_with('#'))
            .collect::<BTreeSet<_>>();
        assert!(fills.len() >= 4, "{name} must have distinct accent colors");
    }

    #[test]
    fn server_and_skills_symbols_are_colorful_and_versioned() {
        let data: Value =
            serde_json::from_slice(&fs::read(brand().join("build.json")).unwrap()).unwrap();
        let provenance: Value =
            serde_json::from_slice(&fs::read(brand().join("provenance.json")).unwrap()).unwrap();
        for name in ["server", "skills-manager"] {
            assert_colored_service(name, &data, &provenance);
        }
        assert_eq!(data["themes"]["bronze"]["frame"], "base/frame.svg");
        let source = read_svg(&brand().join("base/frame.svg")).unwrap();
        let built = read_svg(&brand().join("services/server.svg")).unwrap();
        assert_eq!(attr(&source, "viewBox"), attr(&built, "viewBox"));
        assert!(data["themes"]["bronze"].get("viewBox").is_none());
        assert_eq!(data["png"]["background"], "#0A1928");
        assert!(!brand().join("sources/frame-compact.svg").exists());
        let colors = |name: &str| {
            let root = read_svg(&brand().join(format!("sources/{name}.svg"))).unwrap();
            elements(&root)
                .into_iter()
                .flat_map(|node| [attr(node, "fill"), attr(node, "stroke")])
                .flatten()
                .filter(|value| value.starts_with('#'))
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
        };
        assert!(colors("server").is_disjoint(&colors("skills-manager")));
    }

    #[test]
    fn every_service_icon_has_background_symbol_and_frontmost_ornament() {
        let config: Value =
            serde_json::from_slice(&fs::read(brand().join("build.json")).unwrap()).unwrap();
        for name in config["services"].as_object().unwrap().keys() {
            let built = read_svg(&brand().join(format!("services/{name}.svg"))).unwrap();
            let children = built
                .children
                .iter()
                .filter_map(XMLNode::as_element)
                .collect::<Vec<_>>();
            let background = children
                .iter()
                .position(|element| {
                    element
                        .children
                        .iter()
                        .filter_map(XMLNode::as_element)
                        .any(|path| attr(path, "id") == Some("frame-stone-background"))
                })
                .unwrap();
            let symbol = children
                .iter()
                .position(|element| {
                    element.name == "svg"
                        && attr(element, "id").is_some_and(|id| id.starts_with("service-"))
                })
                .unwrap();
            let frame = children.last().unwrap();
            assert!(
                background < symbol,
                "{name}: background must be below symbol"
            );
            assert!(
                symbol < children.len() - 1,
                "{name}: symbol must be under frame"
            );
            assert_eq!(attr(frame, "id"), Some("frame-foreground"), "{name}");
            assert!(
                frame
                    .children
                    .iter()
                    .filter_map(XMLNode::as_element)
                    .any(|path| { attr(path, "id") == Some("frame-body-color") }),
                "{name}: copper ornaments missing"
            );
            if name == "ghidra" || name == "analysis-g" {
                assert!(
                    !all_svg_elements(&built).iter().any(|element| {
                        element.name == "circle" && attr(element, "class") == Some("cls-28")
                    }),
                    "{name}: charcoal outer circle reappeared"
                );
            }
        }
    }

    #[test]
    fn namespace_and_geometry_are_preserved_by_composition() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("symbol.svg");
        let target = dir.path().join("output.svg");
        fs::write(&source, SYMBOL).unwrap();
        compose(
            &source,
            &target,
            ComposeOptions {
                theme: "bronze",
                scale: 0.5,
                ..Default::default()
            },
        )
        .unwrap();
        let root = read_svg(&target).unwrap();
        let nested = elements(&root)
            .into_iter()
            .find(|e| e.name == "svg" && attr(e, "id") == Some("service-badge"))
            .unwrap();
        assert_eq!(attr(nested, "viewBox"), Some("10 20 200 100"));
        assert_eq!(attr(nested, "preserveAspectRatio"), Some("xMidYMid meet"));
        assert_eq!(
            (attr(nested, "x"), attr(nested, "width")),
            (Some("387"), Some("250"))
        );
        let ids = elements(&root)
            .into_iter()
            .filter_map(|e| attr(e, "id"))
            .collect::<Vec<_>>();
        assert_eq!(
            ids.len(),
            ids.iter().copied().collect::<BTreeSet<_>>().len()
        );
        assert!(ids.contains(&"service-shape"));
        let use_ = elements(&root)
            .into_iter()
            .find(|e| e.name == "use")
            .unwrap();
        assert_eq!(attr(use_, "href"), Some("#service-shape"));
        let group = elements(&root)
            .into_iter()
            .find(|e| e.name == "g" && attr(e, "id") == Some("service-icon"))
            .unwrap();
        assert_eq!(attr(group, "clip-path"), Some("url(#service-clip)"));
    }

    #[test]
    fn palettes_keep_emblem_geometry_and_add_body_fill() {
        for name in ["briareus", "frame"] {
            let original = read_svg(&brand().join(format!("base/{name}-marble.svg"))).unwrap();
            let rendered = read_svg(&brand().join(format!("base/{name}.svg"))).unwrap();
            let a = elements(&original)
                .into_iter()
                .find(|e| attr(e, "id") == Some("emblem"))
                .unwrap();
            let b = elements(&rendered)
                .into_iter()
                .find(|e| attr(e, "id") == Some("emblem"))
                .unwrap();
            assert_eq!(attr(a, "d"), attr(b, "d"));
            let fills = elements(&rendered)
                .into_iter()
                .filter_map(|e| attr(e, "fill"))
                .collect::<BTreeSet<_>>();
            assert!(fills.contains("#E87516") && fills.contains("#0A1928"));
            assert!(!elements(&rendered).iter().any(|e| e.name == "image"));
        }
        let root = read_svg(&brand().join("base/briareus.svg")).unwrap();
        let elements = elements(&root);
        assert_eq!(
            attr(
                elements
                    .iter()
                    .find(|e| attr(e, "id") == Some("body-color"))
                    .unwrap(),
                "fill"
            ),
            Some("#E87516")
        );
        assert_eq!(
            attr(
                elements
                    .iter()
                    .find(|e| attr(e, "id") == Some("stone-background"))
                    .unwrap(),
                "fill"
            ),
            Some("#0A1928")
        );
    }

    #[test]
    fn invalid_or_external_svg_never_creates_output() {
        let dir = TempDir::new().unwrap();
        let icon = dir.path().join("icon.svg");
        let output = dir.path().join("result.svg");
        let invalid = [
            format!(r#"<svg xmlns="{SVG}" viewBox="0 0 0 10"/>"#),
            format!(r#"<svg xmlns="{SVG}" viewBox="0 0 nan 10"/>"#),
            format!(r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><image href="icon.png"/></svg>"#),
            format!(r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><use href="other.svg#x"/></svg>"#),
            format!(r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><g id="x"/><g id="x"/></svg>"#),
            format!(
                r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><style>@import url(https://attacker)</style></svg>"#
            ),
        ];
        for source in invalid {
            fs::write(&icon, source).unwrap();
            assert!(compose(&icon, &output, ComposeOptions::default()).is_err());
            assert!(!output.exists());
        }
        fs::write(&icon, SYMBOL).unwrap();
        assert!(compose(&icon, &icon, ComposeOptions::default()).is_err());
        for scale in [0.0, -1.0, 2.0, f64::NAN] {
            assert!(
                compose(
                    &icon,
                    &output,
                    ComposeOptions {
                        scale,
                        ..Default::default()
                    }
                )
                .is_err()
            );
            assert!(!output.exists());
        }
        let x = Element::parse(
            format!(r#"<svg xmlns="{SVG}" width="240px" height="120px"/>"#).as_bytes(),
        )
        .unwrap();
        assert_eq!(view_box(&x).unwrap(), "0 0 240 120");
        assert_eq!(fs::read_to_string(&icon).unwrap(), SYMBOL);
    }
}
