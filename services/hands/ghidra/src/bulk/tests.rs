use super::*;

#[test]
fn only_absolute_canonical_paths() {
    for invalid in [
        "/", "relative", "/a/", "/a//b", "/../b", "/a/./b", "/a\\b", "/a\nb",
    ] {
        assert!(!path_ok(invalid));
    }
    assert!(path_ok("/firmware/Volume 1/boot.efi"));
}
