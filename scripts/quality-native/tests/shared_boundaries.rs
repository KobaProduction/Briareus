//! Shared crates may transport Hand-owned metadata, never declare a Hand catalog.
use std::{fs, path::Path};
use syn::{
    Expr, ExprCall, ExprMethodCall, ItemConst, Lit, Macro,
    visit::{self, Visit},
};

#[derive(Default)]
struct Boundary {
    common_help: bool,
    errors: Vec<&'static str>,
}

fn literal(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Lit(value) => match &value.lit {
            Lit::Str(s) => Some(s.value()),
            _ => None,
        },
        _ => None,
    }
}

fn instruction_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    [
        "INSTRUCTIONS",
        "GUIDANCE",
        "PROMPT_TEXT",
        "SYSTEM_PROMPT",
        "TOOL_CATALOG",
    ]
    .iter()
    .any(|key| name.ends_with(key))
}

fn embedded(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("/skills/")
        || lower.contains("/prompts/")
        || lower.contains("/instructions/")
        || lower.ends_with(".md")
        || lower.ends_with(".txt")
        || lower.contains("tools.json")
        || lower.contains("catalog.json")
}

fn tool_constructor(node: &ExprCall) -> bool {
    let Expr::Path(p) = &*node.func else {
        return false;
    };
    let mut parts = p.path.segments.iter().rev();
    parts
        .next()
        .is_some_and(|s| s.ident.to_string().starts_with("new"))
        && parts.next().is_some_and(|s| s.ident == "Tool")
}

impl Boundary {
    fn common_lookup(&self, node: &ExprCall) -> bool {
        self.common_help
            && matches!(node.args.first(),
            Some(Expr::Path(p)) if p.path.is_ident("TOOL"))
    }

    fn check_const(&mut self, name: &str, value: &Expr) {
        if instruction_name(name) && literal(value).is_some_and(|s| s.contains(char::is_whitespace))
        {
            self.errors.push("packaged instructions belong to a Hand");
        }
    }
}

impl<'a> Visit<'a> for Boundary {
    fn visit_attribute(&mut self, node: &'a syn::Attribute) {
        if node.path().segments.last().is_some_and(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "tool" | "tool_router" | "tool_handler"
            )
        }) {
            self.errors.push("MCP registration belongs to a Hand");
        }
        visit::visit_attribute(self, node);
    }

    fn visit_item_const(&mut self, node: &'a ItemConst) {
        self.check_const(&node.ident.to_string(), &node.expr);
        visit::visit_item_const(self, node);
    }

    fn visit_item_static(&mut self, node: &'a syn::ItemStatic) {
        self.check_const(&node.ident.to_string(), &node.expr);
        visit::visit_item_static(self, node);
    }

    fn visit_expr_call(&mut self, node: &'a ExprCall) {
        if tool_constructor(node) && !self.common_lookup(node) {
            self.errors.push("Hand tool declaration in shared");
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'a ExprMethodCall) {
        if node.method == "with_instructions" && node.args.iter().any(|a| literal(a).is_some()) {
            self.errors.push("provide instructions through the owner");
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_macro(&mut self, node: &'a Macro) {
        let name = node.path.segments.last().unwrap().ident.to_string();
        let data = node.tokens.to_string();
        if matches!(name.as_str(), "include_str" | "include_bytes" | "include")
            && (embedded(&data.replace('"', "")) || data.contains("services/hands/"))
        {
            self.errors.push("Hand asset included by shared crate");
        }
        if name == "json" && data.contains("\"inputSchema\"") && data.contains("\"name\"") {
            self.errors.push("inline tool schema in shared crate");
        }
        visit::visit_macro(self, node);
    }
}

fn check_file(path: &Path) {
    let relative = path.to_string_lossy().replace('\\', "/");
    assert!(!embedded(&relative), "Hand asset in shared: {relative}");
    if path.extension().is_none_or(|ext| ext != "rs") {
        return;
    }
    let source = fs::read_to_string(path).unwrap();
    let common_help = relative.ends_with("/contracts/guidance/src/help.rs")
        && source.contains("pub const TOOL: &str = \"get_help\";");
    let syntax = syn::parse_file(&source).unwrap_or_else(|e| panic!("{relative}: {e}"));
    let mut guard = Boundary {
        common_help,
        ..Boundary::default()
    };
    guard.visit_file(&syntax);
    assert!(guard.errors.is_empty(), "{relative}: {:?}", guard.errors);
}

fn scan(dir: &Path, in_source: bool) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let name = entry.file_name();
        if entry.file_type().unwrap().is_dir() {
            if in_source || !matches!(name.to_str(), Some("target" | "tests" | "test_support")) {
                scan(&path, in_source || name == "src");
            }
        } else if in_source || name == "build.rs" || name == "SKILL.md" {
            check_file(&path);
        }
    }
}

#[test]
fn shared_crates_only_transport_owner_tools_and_instructions() {
    scan(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shared"),
        false,
    );
}

#[test]
fn rejects_owner_catalogs_and_allows_injected_metadata() {
    for code in [
        r#"#[tool(name="mine")] fn mine() {}"#,
        r#"const MY_GUIDANCE: &str = "Call my tool";"#,
        r#"fn sample() { cfg.with_instructions("Call mine"); }"#,
        r#"fn sample() { Tool::new("mine", "description", schema); }"#,
        r#"fn sample() { include_str!("github_tools.json"); }"#,
        r#"fn sample() { json!({"name":"mine","inputSchema":{}}); }"#,
    ] {
        let mut guard = Boundary::default();
        guard.visit_file(&syn::parse_file(code).unwrap());
        assert!(!guard.errors.is_empty(), "{code}");
    }
    let mut guard = Boundary::default();
    guard.visit_file(
        &syn::parse_file("fn send(owner: Hand) { cfg.with_instructions(owner.text); }").unwrap(),
    );
    assert!(guard.errors.is_empty());
}
