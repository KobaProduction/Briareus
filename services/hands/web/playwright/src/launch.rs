//! Existing Chromium argv manifest, written only on explicit start/restart.
use crate::policy::{ColorScheme, Extensions, PolicyError, PolicyStore, write_json};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const VIEWPORT_WIDTH: u32 = 1280;
pub const VIEWPORT_HEIGHT: u32 = 720;
pub const SCREEN_WIDTH: u32 = 2560;
pub const SCREEN_HEIGHT: u32 = 1440;
pub const LOCALE: &str = "ru";
pub const ACCEPT_LANGUAGE: &str = "ru,en";
pub const POSIX_LOCALE: &str = "ru_RU.UTF-8";
pub const DISPLAY: &str = ":99";

pub fn chromium_args(dri: &Path) -> Vec<String> {
    let hardware = fs::read_dir(dri).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().starts_with("renderD"))
    });
    let mut args = vec![
        "--force-device-scale-factor=2".into(),
        "--use-gl=angle".into(),
    ];
    if hardware {
        args.extend(
            [
                "--use-angle=vulkan",
                "--enable-features=Vulkan,DefaultANGLEVulkan,VulkanFromANGLE",
                "--ignore-gpu-blocklist",
            ]
            .map(str::to_owned),
        );
    } else {
        args.push("--use-angle=swiftshader".into());
    }
    args
}
pub fn arguments(
    policy: &PolicyStore,
    extensions: &Extensions,
    dri: &Path,
) -> Result<Vec<String>, PolicyError> {
    let mut flags = vec![format!("--window-size={VIEWPORT_WIDTH},{VIEWPORT_HEIGHT}")];
    flags.extend(chromium_args(dri));
    if policy.snapshot()?.color_scheme == ColorScheme::Dark {
        flags.push("--force-dark-mode".into());
    }
    let paths = extensions.load_paths()?;
    if !paths.is_empty() {
        let mut encoded = Vec::new();
        for path in &paths {
            let value = path.to_str().ok_or(PolicyError::Invalid)?;
            // A comma is Chromium's list separator, not an escaped path byte.
            if value.contains(',') {
                return Err(PolicyError::Invalid);
            }
            encoded.push(value);
        }
        flags.push(format!("--load-extension={}", encoded.join(",")));
    }
    flags.extend([
        format!("--lang={LOCALE}"),
        format!("--accept-lang={ACCEPT_LANGUAGE}"),
    ]);
    Ok(flags)
}
pub fn write_manifest(
    profile: &Path,
    policy: &PolicyStore,
    extensions: &Extensions,
) -> Result<PathBuf, PolicyError> {
    let path = profile
        .parent()
        .ok_or(PolicyError::Invalid)?
        .join("launch-arguments.json");
    write_json(
        &path,
        &arguments(policy, extensions, Path::new("/dev/dri"))?,
    )?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_preserves_desktop_identity_and_extensions() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("browser/profile");
        let workspace = root.path().join("workspace");
        let extension = workspace.join("extension");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&extension).unwrap();
        let policy = PolicyStore::open(&profile).unwrap();
        let extensions = Extensions::open(&profile, &workspace).unwrap();
        extensions.record("test", &extension).unwrap();
        let flags = arguments(&policy, &extensions, &root.path().join("missing-dri")).unwrap();
        assert_eq!(flags[0], "--window-size=1280,720");
        assert!(flags.contains(&"--use-angle=swiftshader".into()));
        assert!(flags.contains(&"--force-dark-mode".into()));
        assert!(flags.contains(&format!("--load-extension={}", extension.display())));
        policy
            .update(|p| p.color_scheme = ColorScheme::Light)
            .unwrap();
        let dest = write_manifest(&profile, &policy, &extensions).unwrap();
        let saved: Vec<String> = serde_json::from_slice(&fs::read(dest).unwrap()).unwrap();
        assert!(!saved.contains(&"--force-dark-mode".into()));
        assert!(saved.contains(&"--lang=ru".into()));
        assert!(saved.contains(&"--accept-lang=ru,en".into()));
    }
}
