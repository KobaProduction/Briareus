//! Build-only native engine regression runner. Never installed in the Hand image.
mod checkpoint;
mod decompiler;
mod pe;
mod support;
type Case = (&'static str, fn());
fn main() {
    let suites: [(&str, &[Case]); 3] = [
        (
            "loader",
            &[
                ("inventory_overlay_and_imports", pe::inventory),
                (
                    "invalid_directory_is_not_partially_applied",
                    pe::invalid_relocations,
                ),
                ("multi_pe_projects", pe::multi_pe),
                ("elf_projects", pe::elf_projects),
                (
                    "reject_invalid_project_preserves_session",
                    pe::invalid_projects,
                ),
            ],
        ),
        (
            "decompiler",
            &[
                ("exact_loads", decompiler::loads),
                ("exact_stores", decompiler::stores),
                ("conflicting_automatic_locals", decompiler::automatic_locals),
                ("named_local_has_priority", decompiler::named_local),
                (
                    "narrow_stack_hint_does_not_lock_extent",
                    decompiler::narrow_stack,
                ),
                (
                    "auto_compiler_survives_pe_project_restore",
                    decompiler::compiler_profile,
                ),
            ],
        ),
        (
            "checkpoint",
            &[
                (
                    "unknown_return_is_not_a_void_declaration",
                    checkpoint::unknown_return,
                ),
                ("isolation_handoff_and_restart", checkpoint::handoff),
                ("failed_open_preserves_context", checkpoint::failed_open),
                ("base_and_content_identity", checkpoint::identity),
            ],
        ),
    ];
    let selected = std::env::args()
        .nth(1)
        .expect("select loader, decompiler, checkpoint or all");
    assert!(selected == "all" || suites.iter().any(|(s, _)| *s == selected));
    let mut passed = 0;
    for (suite, cases) in suites {
        if selected != "all" && selected != suite {
            continue;
        }
        for (name, run) in cases {
            println!("{suite}/{name}");
            run();
            println!("PASS {suite}/{name}");
            passed += 1;
        }
    }
    println!("Native engine regressions: {passed} passed");
}
