use std::process::{Command, Output};

fn brand(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_briareus-brand"))
        .args(args)
        .output()
        .unwrap()
}

fn assert_error(args: &[&str], message: &str) {
    let output = brand(args);
    assert_eq!(output.status.code(), Some(1), "{args:?}");
    assert!(output.stdout.is_empty(), "{args:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("briareus-brand: {message}\n"),
        "{args:?}"
    );
}

#[test]
fn missing_flag_values_keep_their_specific_errors() {
    for (flag, message) in [
        ("--config", "--config requires a path"),
        ("--icon", "--icon requires path"),
        ("--output", "--output requires path"),
        ("--theme", "--theme requires a value"),
        ("--frame", "--frame requires a value"),
        ("--scale", "--scale requires number"),
    ] {
        assert_error(&["compose", flag], message);
    }
}

#[test]
fn flag_validation_precedes_dispatch_and_path_resolution() {
    assert_error(&["unknown", "--bad"], "Unknown brand argument: --bad");
    assert_error(&["unknown"], "Unknown brand action: unknown");
    assert_error(&["build", "--check"], "build accepts only --config");
    assert_error(
        &["palettes", "--check"],
        "palettes accepts no extra arguments",
    );
    assert_error(&["compose", "--theme", "red"], "Unknown theme red");
    assert_error(&["compose"], "compose --icon is required");
    assert_error(
        &["compose", "--icon", "missing"],
        "compose --output is required",
    );
}

#[test]
fn later_flag_value_wins_and_read_only_frontend_check_succeeds() {
    assert_error(
        &["compose", "--frame", "bad", "--frame", "ornate"],
        "compose --icon is required",
    );
    let result = brand(&["frontend", "--check"]);
    assert!(result.status.success(), "{:?}", result.stderr);
}
