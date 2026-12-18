//! Pre-commit limits for handwritten Rust. This policy has no legacy baseline.
use super::measured;
use anyhow::{Context, Result, ensure};
use syn::{
    Block, FnArg, ImplItemFn, ItemFn, Signature, TraitItemFn, Type,
    visit::{self, Visit},
};

const LIMITS: [(&str, usize); 5] = [
    ("body lines", 20),
    ("AST score", 15),
    ("nesting", 3),
    ("parameters", 5),
    ("bool parameters", 1),
];

struct Visitor<'a> {
    path: &'a str,
    problems: Vec<String>,
}

fn is_bool(arg: &FnArg) -> bool {
    matches!(arg, FnArg::Typed(p) if matches!(p.ty.as_ref(), Type::Path(t) if t.path.is_ident("bool")))
}

fn measures(sig: &Signature, block: &Block) -> [usize; 5] {
    let base = measured(sig, block);
    [
        base.lines,
        base.branch_score,
        base.max_nesting,
        base.args,
        sig.inputs.iter().filter(|a| is_bool(a)).count(),
    ]
}

impl Visitor<'_> {
    fn record(&mut self, sig: &Signature, block: &Block) {
        let line = block.brace_token.span.open().start().line;
        for ((metric, limit), actual) in LIMITS.into_iter().zip(measures(sig, block)) {
            if actual > limit {
                let name = &sig.ident;
                self.problems.push(format!(
                    "{}:{line} {name}: {metric} {actual} > {limit}",
                    self.path
                ));
            }
        }
    }
}

impl<'ast> Visit<'ast> for Visitor<'_> {
    fn visit_item_fn(&mut self, item: &'ast ItemFn) {
        self.record(&item.sig, &item.block);
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast ImplItemFn) {
        self.record(&item.sig, &item.block);
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast TraitItemFn) {
        if let Some(block) = &item.default {
            self.record(&item.sig, block);
        }
        visit::visit_trait_item_fn(self, item);
    }
}

pub fn check(path: &str, source: &str) -> Result<()> {
    let file = syn::parse_file(source).with_context(|| format!("Parse staged Rust {path}"))?;
    let mut visitor = Visitor {
        path,
        problems: Vec::new(),
    };
    visitor.visit_file(&file);
    ensure!(
        visitor.problems.is_empty(),
        "Strict staged AST:\n{}",
        visitor.problems.join("\n")
    );
    Ok(())
}
