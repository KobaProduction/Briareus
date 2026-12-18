//! Fast index-based Rust preflight; the separate native release receipt remains mandatory.
#[path = "../staged_hook/mod.rs"]
mod staged_hook;

fn main() -> anyhow::Result<()> {
    staged_hook::run(&briareus_quality::root()?)
}
