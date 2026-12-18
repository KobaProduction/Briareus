//! AST-based structural debt ratchet; no runtime Hand or external-provider coupling.
//! Scores reflect branching and nesting, not SonarQube's cognitive complexity.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};
use syn::{
    BinOp, Block, ExprBinary, ExprForLoop, ExprIf, ExprLoop, ExprMatch, ExprWhile, ImplItemFn,
    ItemFn, ItemImpl, ItemMod, Signature, TraitItemFn,
    visit::{self, Visit},
};

pub mod strict;

const BASELINE: &str = "scripts/quality-native/rust-structure-baseline.json";
const SCHEMA: u32 = 1;
const MAX_REPORT: usize = 18;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Metrics {
    lines: usize,
    branch_score: usize,
    max_nesting: usize,
    args: usize,
}

#[derive(Clone, Copy)]
struct Limits {
    lines: usize,
    branch_score: usize,
    max_nesting: usize,
    args: usize,
}

impl Limits {
    fn for_test(test: bool) -> Self {
        if test {
            Self {
                lines: 160,
                branch_score: 35,
                max_nesting: 5,
                args: 7,
            }
        } else {
            Self {
                lines: 80,
                branch_score: 20,
                max_nesting: 4,
                args: 7,
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Baseline {
    schema: u32,
    exceptions: BTreeMap<String, Metrics>,
}

#[derive(Clone)]
struct Function {
    id: String,
    path: String,
    line: usize,
    test: bool,
    metrics: Metrics,
}

#[derive(Default)]
struct BranchMeter {
    score: usize,
    depth: usize,
    max_depth: usize,
}

impl BranchMeter {
    fn enter(&mut self) {
        self.score += 1 + self.depth;
        self.depth += 1;
        self.max_depth = self.max_depth.max(self.depth);
    }
    fn leave(&mut self) {
        self.depth -= 1;
    }
}

impl<'ast> Visit<'ast> for BranchMeter {
    fn visit_expr_if(&mut self, n: &'ast ExprIf) {
        self.enter();
        visit::visit_expr_if(self, n);
        self.leave();
    }
    fn visit_expr_match(&mut self, n: &'ast ExprMatch) {
        self.enter();
        self.score += n.arms.iter().filter(|arm| arm.guard.is_some()).count();
        visit::visit_expr_match(self, n);
        self.leave();
    }
    fn visit_expr_for_loop(&mut self, n: &'ast ExprForLoop) {
        self.enter();
        visit::visit_expr_for_loop(self, n);
        self.leave();
    }
    fn visit_expr_while(&mut self, n: &'ast ExprWhile) {
        self.enter();
        visit::visit_expr_while(self, n);
        self.leave();
    }
    fn visit_expr_loop(&mut self, n: &'ast ExprLoop) {
        self.enter();
        visit::visit_expr_loop(self, n);
        self.leave();
    }
    fn visit_expr_binary(&mut self, n: &'ast ExprBinary) {
        if matches!(n.op, BinOp::And(_) | BinOp::Or(_)) {
            self.score += 1;
        }
        visit::visit_expr_binary(self, n);
    }
}

struct Collector<'a> {
    path: &'a str,
    scope: Vec<String>,
    test_scope: bool,
    occurrences: BTreeMap<String, usize>,
    functions: Vec<Function>,
}

impl Collector<'_> {
    fn record(&mut self, name: &str, signature: &Signature, block: &Block) {
        let id = self.next_id(name);
        let test =
            self.test_scope || self.path.contains("/tests/") || self.path.ends_with("/tests.rs");
        self.functions.push(Function {
            id,
            path: self.path.into(),
            line: block.brace_token.span.open().start().line,
            test,
            metrics: measured(signature, block),
        });
    }

    fn next_id(&mut self, name: &str) -> String {
        let qualified = self
            .scope
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(name))
            .collect::<Vec<_>>()
            .join("::");
        let occurrence = self.occurrences.entry(qualified.clone()).or_default();
        let id = format!("{}::{qualified}#{occurrence}", self.path);
        *occurrence += 1;
        id
    }
}

impl<'ast> Visit<'ast> for Collector<'_> {
    fn visit_item_fn(&mut self, n: &'ast ItemFn) {
        self.record(&n.sig.ident.to_string(), &n.sig, &n.block);
    }
    fn visit_impl_item_fn(&mut self, n: &'ast ImplItemFn) {
        self.record(&n.sig.ident.to_string(), &n.sig, &n.block);
    }
    fn visit_trait_item_fn(&mut self, n: &'ast TraitItemFn) {
        if let Some(body) = &n.default {
            self.record(&n.sig.ident.to_string(), &n.sig, body);
        }
    }
    fn visit_item_impl(&mut self, n: &'ast ItemImpl) {
        let name = match n.self_ty.as_ref() {
            syn::Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
            _ => None,
        }
        .unwrap_or_else(|| "impl".into());
        self.scope.push(name);
        visit::visit_item_impl(self, n);
        self.scope.pop();
    }
    fn visit_item_mod(&mut self, n: &'ast ItemMod) {
        self.scope.push(n.ident.to_string());
        let previous = self.test_scope;
        self.test_scope |= n.ident == "tests"
            || n.attrs.iter().any(|a| {
                a.path().is_ident("cfg")
                    && match &a.meta {
                        syn::Meta::List(list) => list.tokens.to_string() == "test",
                        _ => false,
                    }
            });
        visit::visit_item_mod(self, n);
        self.test_scope = previous;
        self.scope.pop();
    }
}

fn scan_file(path: &str, source: &str) -> Result<Vec<Function>> {
    let file = syn::parse_file(source).with_context(|| format!("Rust syntax: {path}"))?;
    let mut collector = Collector {
        path,
        scope: Vec::new(),
        test_scope: false,
        occurrences: BTreeMap::new(),
        functions: Vec::new(),
    };
    collector.visit_file(&file);
    Ok(collector.functions)
}

fn inventory(root: &Path) -> Result<Vec<Function>> {
    let mut functions = Vec::new();
    for path in super::inputs(root)? {
        if !path.ends_with(".rs")
            || !["services/", "shared/", "scripts/"]
                .iter()
                .any(|prefix| path.starts_with(prefix))
        {
            continue;
        }
        let source = fs::read_to_string(root.join(&path))
            .with_context(|| format!("Read Rust source: {path}"))?;
        functions.extend(scan_file(&path, &source)?);
    }
    Ok(functions)
}

fn excess(metrics: Metrics, limits: Limits) -> bool {
    metrics.lines > limits.lines
        || metrics.branch_score > limits.branch_score
        || metrics.max_nesting > limits.max_nesting
        || metrics.args > limits.args
}

fn baseline(functions: &[Function]) -> Baseline {
    Baseline {
        schema: SCHEMA,
        exceptions: functions
            .iter()
            .filter(|f| excess(f.metrics, Limits::for_test(f.test)))
            .map(|f| (f.id.clone(), f.metrics))
            .collect(),
    }
}

pub fn emit_baseline(root: &Path) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&baseline(&inventory(root)?))?
    );
    Ok(())
}

pub fn report(root: &Path) -> Result<()> {
    let mut items = inventory(root)?;
    let oversized = items
        .iter()
        .filter(|f| excess(f.metrics, Limits::for_test(f.test)))
        .count();
    println!(
        "Rust AST: {} functions; {oversized} exceed configured structural limits",
        items.len()
    );
    items.sort_by_key(|f| std::cmp::Reverse((f.metrics.branch_score, f.metrics.lines)));
    for item in items.iter().take(MAX_REPORT) {
        show(item);
    }
    Ok(())
}

fn show(f: &Function) {
    println!(
        "score={} lines={} nesting={} args={} {}:{} ({})",
        f.metrics.branch_score,
        f.metrics.lines,
        f.metrics.max_nesting,
        f.metrics.args,
        f.path,
        f.line,
        f.id
    );
}

fn measured(signature: &Signature, block: &Block) -> Metrics {
    let mut meter = BranchMeter::default();
    meter.visit_block(block);
    let span = block.brace_token.span;
    Metrics {
        lines: span
            .close()
            .end()
            .line
            .saturating_sub(span.open().start().line)
            + 1,
        branch_score: meter.score,
        max_nesting: meter.max_depth,
        args: signature.inputs.len(),
    }
}

fn validate(functions: &[Function], recorded: &Baseline) -> Result<()> {
    ensure!(
        recorded.schema == SCHEMA,
        "Unsupported Rust structure baseline schema"
    );
    let actual = baseline(functions);
    let problems = drift(recorded, &actual);
    if !problems.is_empty() {
        bail!(
            "Rust structural baseline drift ({}):\n{}",
            problems.len(),
            problems.into_iter().take(12).collect::<Vec<_>>().join("\n")
        );
    }
    Ok(())
}

fn drift(recorded: &Baseline, actual: &Baseline) -> Vec<String> {
    let mut problems = Vec::new();
    for (id, metrics) in &actual.exceptions {
        if recorded.exceptions.get(id) != Some(metrics) {
            problems.push(format!(
                "Unreviewed Rust structural exception: {id} {metrics:?}"
            ));
        }
    }
    for id in recorded.exceptions.keys() {
        if !actual.exceptions.contains_key(id) {
            problems.push(format!("Obsolete Rust structural exception: {id}"));
        }
    }
    problems
}

fn prevent_regression(previous: &Baseline, current: &Baseline) -> Result<()> {
    ensure!(
        previous.schema == SCHEMA,
        "Invalid previous Rust baseline schema"
    );
    for (id, metrics) in &current.exceptions {
        let prior = previous.exceptions.get(id);
        ensure!(
            prior.is_some_and(|p| metrics.lines <= p.lines
                && metrics.branch_score <= p.branch_score
                && metrics.max_nesting <= p.max_nesting
                && metrics.args <= p.args),
            "New or increased Rust structural debt: {id} {metrics:?} (previous: {prior:?})"
        );
    }
    Ok(())
}

fn previous_baseline(root: &Path) -> Result<Option<Baseline>> {
    let spec = format!("{}:{BASELINE}", baseline_revision(root)?);
    let exists = std::process::Command::new("git")
        .current_dir(root)
        .args(["cat-file", "-e", &spec])
        .output()?
        .status
        .success();
    if !exists {
        return Ok(None);
    }
    let bytes = super::git(root, &["show", &spec])?;
    Ok(Some(
        serde_json::from_slice(&bytes).context("Invalid previous Rust baseline")?,
    ))
}

fn baseline_revision(root: &Path) -> Result<&'static str> {
    let staged = !super::git(root, &["diff", "--cached", "--name-only", "-z"])?.is_empty();
    if !staged && std::env::var_os("CI").is_some() {
        super::git(root, &["rev-parse", "--verify", "HEAD^"])?;
        return Ok("HEAD^");
    }
    Ok("HEAD")
}

pub fn check(root: &Path) -> Result<()> {
    let recorded: Baseline = serde_json::from_slice(
        &fs::read(root.join(BASELINE)).context("Rust quality baseline missing")?,
    )
    .context("Invalid Rust quality baseline")?;
    let functions = inventory(root)?;
    validate(&functions, &recorded)?;
    if let Some(previous) = previous_baseline(root)? {
        prevent_regression(&previous, &recorded)?;
    }
    println!(
        "Rust structural debt ratchet passed: {} functions",
        functions.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nesting_and_boolean_branches_are_measured_without_macro_expansion() {
        let source = "fn sample(a: bool, b: bool) { if a && b { for x in 0..3 { if x > 0 { } } } }";
        let f = scan_file("services/demo/src/lib.rs", source)
            .unwrap()
            .remove(0);
        assert_eq!((f.metrics.branch_score, f.metrics.max_nesting), (7, 3));
    }
    #[test]
    fn existing_exception_can_only_shrink_and_must_be_updated_when_resolved() {
        let source = "fn sample() { if true { if true { if true { if true { if true {} } } } } }";
        let old = scan_file("services/demo/src/lib.rs", source).unwrap();
        let prior = baseline(&old);
        assert_eq!(prior.exceptions.len(), 1);
        assert!(validate(&old, &prior).is_ok());

        let larger = scan_file("services/demo/src/lib.rs",
            "fn sample() { if true { if true { if true { if true { if true { if true {} } } } } } }").unwrap();
        assert!(validate(&larger, &prior).is_err());
        assert!(prevent_regression(&prior, &baseline(&larger)).is_err());

        let smaller = scan_file("services/demo/src/lib.rs", "fn sample() { if true {} }").unwrap();
        assert!(validate(&smaller, &prior).is_err());
        assert!(prevent_regression(&prior, &baseline(&smaller)).is_ok());
    }

    #[test]
    fn nested_test_modules_have_different_limits_and_function_identity() {
        let items = scan_file(
            "services/demo/src/lib.rs",
            "#[cfg(test)] mod specs { fn example() {} } mod runtime { fn example() {} }",
        )
        .unwrap();
        assert_eq!(items.len(), 2);
        assert_ne!(items[0].id, items[1].id);
        assert!(items[0].test);
        assert!(!items[1].test);
    }
}
