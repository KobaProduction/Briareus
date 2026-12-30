use super::assets::build_svg_assets;
use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use tempfile::TempDir;

const SYMBOL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" id="badge" viewBox="10 20 200 100"><title id="title">Provider</title><defs><linearGradient id="paint"><stop stop-color="#FC6D26"/></linearGradient><clipPath id="clip"><rect x="10" y="20" width="200" height="100"/></clipPath></defs><g id="icon" clip-path="url(#clip)"><path id="shape" fill="url(#paint)" d="M10 20h200v100z"/><use href="#shape"/></g></svg>"##;

fn elements(root: &Element) -> Vec<&Element> {
    all_svg_elements(root)
}
#[test]
fn frontend_assets_match_canonical_brand_without_writes() {
    let config_path = brand().join("build.json");
    let count = sync_frontend_services(&config_path, true).unwrap();
    let data: Value = serde_json::from_slice(&fs::read(config_path).unwrap()).unwrap();
    assert_brand_owners(&data, count);
    assert_upload_icons(&data);
}

fn assert_brand_owners(data: &Value, count: usize) {
    let assets = data["services"].as_object().unwrap();
    assert!(!assets.is_empty());
    assert_eq!(count, assets.len());
    let hands = root().join("services/hands");
    for id in assets.keys() {
        let direct = hands.join(id).join("docker-compose.yaml");
        let grouped = fs::read_dir(&hands)
            .unwrap()
            .flatten()
            .any(|entry| entry.path().join(id).join("docker-compose.yaml").is_file());
        assert!(direct.is_file() || grouped, "brand without Hand: {id}");
    }
}

fn assert_upload_icons(data: &Value) {
    let icons = brand().join(data["output"].as_str().unwrap());
    for entry in fs::read_dir(&icons).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "png") {
            assert_upload_png(&path, &data["png"]);
        }
    }
}

fn assert_upload_png(path: &Path, png: &Value) {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() as u64 <= png["maxBytes"].as_u64().unwrap());
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let size = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    assert_eq!(size, u32::from_be_bytes(bytes[20..24].try_into().unwrap()));
    assert_eq!(size, 256, "MCP upload icons must be full-resolution");
    assert!(png["sizes"].as_array().unwrap().contains(&json!(size)));
}

#[test]
fn configured_svg_build_keeps_badge_above_the_symbol_and_under_the_frame() {
    let dest = TempDir::new().unwrap();
    let mut config: Value =
        serde_json::from_slice(&fs::read(brand().join("build.json")).unwrap()).unwrap();
    config["services"] = json!({"analysis-g": config["services"]["analysis-g"].clone()});
    config["output"] = json!(dest.path());
    let target = dest.path().join("analysis-g.svg");
    let jobs = build_svg_assets(&brand(), &config).unwrap();
    assert_eq!(
        jobs,
        vec![json!({"svg":target,"png":target.with_extension("png")})]
    );
    let built = read_svg(&target).unwrap();
    assert_service_frame(&built, "analysis-g");
    assert_rendered_badge(&built);
}

fn assert_rendered_badge(built: &Element) {
    let children = built
        .children
        .iter()
        .filter_map(XMLNode::as_element)
        .collect::<Vec<_>>();
    let badge = children[children.len() - 2];
    assert_eq!(attr(badge, "x"), Some("630"));
    assert_eq!(attr(badge, "y"), Some("655"));
    assert_eq!(attr(badge, "width"), Some("204"));
    assert_eq!(attr(badge, "height"), Some("153"));
    assert!(
        !elements(built)
            .iter()
            .any(|e| e.name == "circle" && attr(e, "class") == Some("cls-28"))
    );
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
    assert_bronze_frame(&data);
    assert!(source_colors("server").is_disjoint(&source_colors("skills-manager")));
}

fn assert_bronze_frame(data: &Value) {
    assert_eq!(data["themes"]["bronze"]["frame"], "base/frame.svg");
    let source = read_svg(&brand().join("base/frame.svg")).unwrap();
    let built = read_svg(&brand().join("services/server.svg")).unwrap();
    assert_eq!(attr(&source, "viewBox"), attr(&built, "viewBox"));
    assert!(data["themes"]["bronze"].get("viewBox").is_none());
    assert_eq!(data["png"]["background"], "#0A1928");
    assert!(!brand().join("sources/frame-compact.svg").exists());
}

fn source_colors(name: &str) -> BTreeSet<String> {
    let root = read_svg(&brand().join(format!("sources/{name}.svg"))).unwrap();
    elements(&root)
        .into_iter()
        .flat_map(|node| [attr(node, "fill"), attr(node, "stroke")])
        .flatten()
        .filter(|value| value.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_service_icon_has_background_symbol_and_frontmost_ornament() {
    let config: Value =
        serde_json::from_slice(&fs::read(brand().join("build.json")).unwrap()).unwrap();
    for name in config["services"].as_object().unwrap().keys() {
        let built = read_svg(&brand().join(format!("services/{name}.svg"))).unwrap();
        assert_service_frame(&built, name);
        if name == "ghidra" || name == "analysis-g" {
            assert!(
                !elements(&built).iter().any(|element| {
                    element.name == "circle" && attr(element, "class") == Some("cls-28")
                }),
                "{name}: charcoal outer circle reappeared"
            );
        }
    }
}

fn assert_service_frame(built: &Element, name: &str) {
    let children = built
        .children
        .iter()
        .filter_map(XMLNode::as_element)
        .collect::<Vec<_>>();
    assert_symbol_between_frame_layers(&children, name);
    assert_foreground_frame(children.last().unwrap(), name);
}

fn assert_symbol_between_frame_layers(children: &[&Element], name: &str) {
    let background = children
        .iter()
        .position(|element| has_child_id(element, "frame-stone-background"))
        .unwrap();
    let symbol = children
        .iter()
        .position(|element| is_service_symbol(element))
        .unwrap();
    assert!(
        background < symbol,
        "{name}: background must be below symbol"
    );
    assert!(
        symbol < children.len() - 1,
        "{name}: symbol must be under frame"
    );
}

fn assert_foreground_frame(frame: &Element, name: &str) {
    assert_eq!(attr(frame, "id"), Some("frame-foreground"), "{name}");
    assert!(
        has_child_id(frame, "frame-body-color"),
        "{name}: copper ornaments missing"
    );
}

fn is_service_symbol(element: &Element) -> bool {
    element.name == "svg" && attr(element, "id").is_some_and(|id| id.starts_with("service-"))
}

fn has_child_id(element: &Element, id: &str) -> bool {
    element
        .children
        .iter()
        .filter_map(XMLNode::as_element)
        .any(|child| attr(child, "id") == Some(id))
}

#[test]
fn namespace_and_geometry_are_preserved_by_composition() {
    let root = composed_badge();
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
    assert_namespaced_references(&root);
}

fn composed_badge() -> Element {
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
    read_svg(&target).unwrap()
}

fn assert_unique_ids(root: &Element) {
    let ids = elements(root)
        .into_iter()
        .filter_map(|e| attr(e, "id"))
        .collect::<Vec<_>>();
    assert_eq!(
        ids.len(),
        ids.iter().copied().collect::<BTreeSet<_>>().len()
    );
    assert!(ids.contains(&"service-shape"));
}

fn assert_namespaced_references(root: &Element) {
    assert_unique_ids(root);
    let use_ = elements(root)
        .into_iter()
        .find(|e| e.name == "use")
        .unwrap();
    assert_eq!(attr(use_, "href"), Some("#service-shape"));
    let group = elements(root)
        .into_iter()
        .find(|e| e.name == "g" && attr(e, "id") == Some("service-icon"))
        .unwrap();
    assert_eq!(attr(group, "clip-path"), Some("url(#service-clip)"));
}

#[test]
fn palettes_keep_emblem_geometry_and_add_body_fill() {
    for name in ["briareus", "frame"] {
        assert_palette_geometry(name);
    }
    let root = read_svg(&brand().join("base/briareus.svg")).unwrap();
    let by_id = |id| {
        elements(&root)
            .into_iter()
            .find(|e| attr(e, "id") == Some(id))
            .unwrap()
    };
    assert_eq!(attr(by_id("body-color"), "fill"), Some("#E87516"));
    assert_eq!(attr(by_id("stone-background"), "fill"), Some("#0A1928"));
}

fn assert_palette_geometry(name: &str) {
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

#[test]
fn invalid_or_external_svg_never_creates_output() {
    let dir = TempDir::new().unwrap();
    let icon = dir.path().join("icon.svg");
    let output = dir.path().join("result.svg");
    for source in invalid_symbols() {
        fs::write(&icon, source).unwrap();
        assert!(compose(&icon, &output, ComposeOptions::default()).is_err());
        assert!(!output.exists());
    }
    fs::write(&icon, SYMBOL).unwrap();
    assert!(compose(&icon, &icon, ComposeOptions::default()).is_err());
    assert_invalid_scales(&icon, &output);
    assert_px_dimensions_form_view_box();
    assert_eq!(fs::read_to_string(&icon).unwrap(), SYMBOL);
}

fn invalid_symbols() -> [String; 6] {
    [
        format!(r#"<svg xmlns="{SVG}" viewBox="0 0 0 10"/>"#),
        format!(r#"<svg xmlns="{SVG}" viewBox="0 0 nan 10"/>"#),
        format!(r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><image href="icon.png"/></svg>"#),
        format!(r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><use href="other.svg#x"/></svg>"#),
        format!(r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><g id="x"/><g id="x"/></svg>"#),
        format!(
            r#"<svg xmlns="{SVG}" viewBox="0 0 10 10"><style>@import url(https://attacker)</style></svg>"#
        ),
    ]
}

fn assert_invalid_scales(icon: &Path, output: &Path) {
    for scale in [0.0, -1.0, 2.0, f64::NAN] {
        assert!(
            compose(
                icon,
                output,
                ComposeOptions {
                    scale,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(!output.exists());
    }
}

fn assert_px_dimensions_form_view_box() {
    let x =
        Element::parse(format!(r#"<svg xmlns="{SVG}" width="240px" height="120px"/>"#).as_bytes())
            .unwrap();
    assert_eq!(view_box(&x).unwrap(), "0 0 240 120");
}
