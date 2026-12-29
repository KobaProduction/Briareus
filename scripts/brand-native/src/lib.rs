//! Native, self-contained SVG service branding and asset delivery.
//! The existing Node.js renderer remains the sole PNG rasterizer.
mod assets;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
pub use assets::{build_all, sync_frontend_services};
use regex::Regex;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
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
        let mut content = attribute_content(element);
        validate_local_hrefs(element)?;
        if lower == "style" {
            append_style_content(element, &mut content);
        }
        validate_svg_resources(&content, &regex)?;
    }
    Ok(())
}

fn attribute_content(element: &Element) -> String {
    element
        .attributes
        .values()
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

fn validate_local_hrefs(element: &Element) -> Result<()> {
    for (key, value) in &element.attributes {
        if key.rsplit(':').next() == Some("href") {
            ensure!(
                value.starts_with('#'),
                "SVG references must be local fragments"
            );
        }
    }
    Ok(())
}

fn append_style_content(element: &Element, content: &mut String) {
    for node in &element.children {
        if let XMLNode::Text(text) | XMLNode::CData(text) = node {
            content.push_str(text);
        }
    }
}

fn validate_svg_resources(content: &str, regex: &Regex) -> Result<()> {
    ensure!(
        !content.to_ascii_lowercase().contains("@import"),
        "SVG must be self-contained"
    );
    for matched in regex.captures_iter(content) {
        let resource = matched[1].trim().trim_matches(['"', '\'']);
        ensure!(
            resource.starts_with('#'),
            "SVG external resources are unsupported"
        );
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
    Ok(parse_view_box(&raw)?
        .iter()
        .map(|n| format!("{n}"))
        .collect::<Vec<_>>()
        .join(" "))
}

fn parse_view_box(raw: &str) -> Result<Vec<f64>> {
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
    Ok(numbers)
}

fn rewrite_ref(value: &str, old: &str, new: &str) -> String {
    let needle = format!("#{old}");
    let mut output = String::new();
    let mut remaining = value;
    while let Some(pos) = remaining.find(&needle) {
        output.push_str(&remaining[..pos]);
        let after = &remaining[pos + needle.len()..];
        if is_fragment_boundary(after) {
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

fn is_fragment_boundary(rest: &str) -> bool {
    rest.chars()
        .next()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && !['_', '.', '-'].contains(&c))
}

fn namespace_ids(root: &mut Element, prefix: &str) -> Result<()> {
    let mut ids = BTreeMap::<String, String>::new();
    for id in all_svg_elements(root)
        .into_iter()
        .filter_map(|element| attr(element, "id"))
    {
        ensure!(!ids.contains_key(id), "SVG contains duplicate id: {id}");
        ids.insert(id.to_owned(), format!("{prefix}-{id}"));
    }
    each_mut(root, &mut |element| apply_namespace(element, &ids));
    Ok(())
}

fn apply_namespace(element: &mut Element, ids: &BTreeMap<String, String>) {
    for (key, value) in &mut element.attributes {
        rewrite_attribute(key, value, ids);
    }
    if element.name != "style" {
        return;
    }
    for node in &mut element.children {
        if let XMLNode::Text(text) | XMLNode::CData(text) = node {
            rewrite_fragments(text, ids);
        }
    }
}

fn rewrite_attribute(key: &str, value: &mut String, ids: &BTreeMap<String, String>) {
    match key {
        "id" => {
            if let Some(new) = ids.get(value) {
                *value = new.clone();
            }
        }
        "aria-labelledby" | "aria-describedby" => {
            *value = value
                .split_whitespace()
                .map(|token| ids.get(token).map_or(token, String::as_str))
                .collect::<Vec<_>>()
                .join(" ");
        }
        _ => rewrite_fragments(value, ids),
    }
}

fn rewrite_fragments(value: &mut String, ids: &BTreeMap<String, String>) {
    for (old, new) in ids {
        *value = rewrite_ref(value, old, new);
    }
}

fn recolor(root: &mut Element, theme: &str, structure: &[usize]) -> Result<()> {
    let (background, foreground) = palette_colors(theme)?;
    let stone = if structure.is_empty() {
        background
    } else {
        foreground
    };
    each_mut(root, &mut |element| match attr(element, "id") {
        Some("marble" | "stone-background") => set(element, "fill", stone),
        Some("emblem") => set(element, "fill", foreground),
        _ => {}
    });
    if !structure.is_empty() {
        add_body_color(root, structure, background)?;
    }
    Ok(())
}

fn palette_colors(theme: &str) -> Result<(&'static str, &'static str)> {
    match theme {
        "marble" => Ok(("#E8E5DD", "#171A1D")),
        "bronze" => Ok(("#E87516", "#0A1928")),
        _ => bail!("Unknown palette {theme}"),
    }
}

fn add_body_color(root: &mut Element, structure: &[usize], background: &str) -> Result<()> {
    let group = root
        .children
        .iter_mut()
        .filter_map(XMLNode::as_mut_element)
        .find(|elem| elem.name == "g")
        .context("Expected the master geometry group")?;
    let contours = emblem_body_contours(group, structure)?;
    let mut body = Element::new("path");
    set(&mut body, "id", "body-color");
    set(&mut body, "fill", background);
    set(&mut body, "d", contours);
    group.children.push(XMLNode::Element(body));
    Ok(())
}

fn emblem_body_contours(group: &Element, structure: &[usize]) -> Result<String> {
    let source = group
        .children
        .iter()
        .filter_map(XMLNode::as_element)
        .find(|elem| elem.name == "path" && attr(elem, "id") == Some("emblem"))
        .context("Expected the master emblem path")?;
    Ok(attr(source, "d")
        .unwrap_or("")
        .split("M ")
        .filter(|s| !s.trim().is_empty())
        .enumerate()
        .filter(|(i, _)| !structure.contains(i))
        .map(|(_, part)| format!("M {part}"))
        .collect::<Vec<_>>()
        .join(" "))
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
    let background_path = take_frame_background(&mut frame)?;
    let mut background = frame.clone();
    background.children = vec![background_path];
    set(&mut frame, "id", "frame-foreground");
    root.children.insert(index, XMLNode::Element(background));
    root.children.push(XMLNode::Element(frame));
    Ok(())
}

fn take_frame_background(frame: &mut Element) -> Result<XMLNode> {
    let index = frame
        .children
        .iter()
        .position(|node| {
            matches!(node, XMLNode::Element(e)
            if attr(e, "id") == Some("frame-stone-background"))
        })
        .context("Missing Briareus background path")?;
    Ok(frame.children.remove(index))
}

pub fn compose(icon: &Path, output: &Path, options: ComposeOptions<'_>) -> Result<()> {
    ensure!(
        options.scale.is_finite() && options.scale > 0.0 && options.scale <= 1.25,
        "Scale must be greater than zero and no greater than 1.25"
    );
    let frame = compose_frame(&options);
    ensure_distinct_svg(icon, &frame, output)?;
    let mut root = read_svg(&frame)?;
    let mut symbol = compose_symbol(icon, options.prepared, options.color)?;
    namespace_ids(&mut root, "frame")?;
    namespace_ids(&mut symbol, "service")?;
    place_symbol(&mut symbol, options.slot.unwrap_or(SLOT), options.scale)?;
    update_title(&mut root, icon);
    root.children.push(XMLNode::Element(symbol));
    place_frame_foreground_last(&mut root)?;
    write_svg(&root, output)
}

fn compose_frame(options: &ComposeOptions<'_>) -> PathBuf {
    options
        .frame_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| {
            brand().join(if options.theme == "marble" {
                "base/frame-marble.svg"
            } else {
                "base/frame.svg"
            })
        })
}

fn ensure_distinct_svg(icon: &Path, frame: &Path, output: &Path) -> Result<()> {
    let icon_absolute = fs::canonicalize(icon).context("Source icon is unavailable")?;
    let frame_absolute = fs::canonicalize(frame).context("Frame icon is unavailable")?;
    if let Ok(existing) = fs::canonicalize(output) {
        ensure!(
            existing != icon_absolute && existing != frame_absolute,
            "Output must not overwrite the input icon or frame"
        );
    }
    Ok(())
}

fn compose_symbol(icon: &Path, prepared: Option<Element>, color: Option<&str>) -> Result<Element> {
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
    Ok(symbol)
}

fn place_symbol(symbol: &mut Element, slot: [f64; 4], scale: f64) -> Result<()> {
    let [x, y, width, height] = slot;
    ensure!(
        slot.iter().all(|v| v.is_finite()) && width > 0.0 && height > 0.0,
        "Invalid finite frame slot"
    );
    set(symbol, "x", format!("{}", x + width * (1.0 - scale) / 2.0));
    set(symbol, "y", format!("{}", y + height * (1.0 - scale) / 2.0));
    set(symbol, "width", format!("{}", width * scale));
    set(symbol, "height", format!("{}", height * scale));
    set(symbol, "preserveAspectRatio", "xMidYMid meet");
    set(symbol, "overflow", "hidden");
    if attr(symbol, "id").is_none() {
        set(symbol, "id", "service-icon");
    }
    Ok(())
}

fn update_title(root: &mut Element, icon: &Path) {
    if let Some(title) = root
        .children
        .iter_mut()
        .filter_map(XMLNode::as_mut_element)
        .find(|elem| elem.name == "title")
    {
        title.children = vec![XMLNode::Text(format!(
            "{} / Briareus",
            icon.file_stem().unwrap_or_default().to_string_lossy()
        ))];
    }
}
