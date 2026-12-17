use std::path::{Path, PathBuf};
use wingman_brain::bundle::{self, Platform, node_name, paths_for, pi_dir_for, resolve_in};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("wingman-bundle-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn touch(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

#[test]
fn mac_app_bundle_uses_contents_resources() {
    let exe = Path::new("/Applications/Wingman.app/Contents/MacOS/wingman-rune");
    let dir = pi_dir_for(Platform::MacOs, exe);
    assert_eq!(dir, Path::new("/Applications/Wingman.app/Contents/Resources/pi"));
    let rt = paths_for(Platform::MacOs, exe, None, None);
    assert_eq!(rt.node, Path::new("/Applications/Wingman.app/Contents/Resources/pi/node"));
    assert_eq!(rt.cli, Path::new("/Applications/Wingman.app/Contents/Resources/pi/dist/cli.js"));
    assert_eq!(rt.extension, Path::new("/Applications/Wingman.app/Contents/Resources/pi/wingman.ts"));
}

#[test]
fn mac_dev_build_uses_dir_beside_exe() {
    let exe = Path::new("/Users/me/wingman-rune/target/debug/wingman-rune");
    assert_eq!(pi_dir_for(Platform::MacOs, exe), Path::new("/Users/me/wingman-rune/target/debug/resources/pi"));
}

#[test]
fn windows_uses_resources_beside_exe_and_node_exe() {
    let exe = Path::new("C:\\Apps\\Wingman\\wingman.exe");
    let rt = paths_for(Platform::Windows, exe, None, None);
    assert_eq!(rt.dir, PathBuf::from("C:\\Apps\\Wingman").join("resources").join("pi"));
    assert_eq!(rt.node, PathBuf::from("C:\\Apps\\Wingman").join("resources").join("pi").join("node.exe"));
    assert_eq!(rt.cli, PathBuf::from("C:\\Apps\\Wingman").join("resources").join("pi").join("dist").join("cli.js"));
    assert_eq!(node_name(Platform::Windows), "node.exe");
    assert_eq!(node_name(Platform::MacOs), "node");
}

#[test]
fn linux_uses_usr_share() {
    let exe = Path::new("/usr/bin/wingman");
    let rt = paths_for(Platform::Linux, exe, None, None);
    assert_eq!(rt.dir, Path::new("/usr/share/wingman/pi"));
    assert_eq!(rt.node, Path::new("/usr/share/wingman/pi/node"));
    assert_eq!(rt.cli, Path::new("/usr/share/wingman/pi/dist/cli.js"));
    assert_eq!(rt.extension, Path::new("/usr/share/wingman/pi/wingman.ts"));
}

#[test]
fn env_overrides_replace_dir_and_node() {
    let exe = Path::new("/opt/Wingman/wingman");
    let rt = paths_for(Platform::Linux, exe, Some(Path::new("/custom/pi")), Some(Path::new("/custom/node")));
    assert_eq!(rt.dir, Path::new("/custom/pi"));
    assert_eq!(rt.node, Path::new("/custom/node"));
    assert_eq!(rt.cli, Path::new("/custom/pi/dist/cli.js"));
    assert_eq!(rt.extension, Path::new("/custom/pi/wingman.ts"));
}

#[test]
fn resolve_in_requires_all_three_files() {
    let root = tmp("resolve");
    let exe = root.join("bin").join("wingman");
    // Can't write /usr/share in tests; use env_dir override to point at the temp dir.
    let rt = resolve_in(Platform::Linux, &exe, Some(&root), None);
    assert!(rt.is_none(), "nothing installed yet");

    touch(&root.join("node"));
    touch(&root.join("dist").join("cli.js"));
    assert!(resolve_in(Platform::Linux, &exe, Some(&root), None).is_none(), "extension missing");

    touch(&root.join("wingman.ts"));
    let rt = resolve_in(Platform::Linux, &exe, Some(&root), None).expect("all files present");
    assert_eq!(rt.node, root.join("node"));
    assert_eq!(rt.cli, root.join("dist").join("cli.js"));
    assert_eq!(rt.extension, root.join("wingman.ts"));

    // WINGMAN_PI_NODE override: node lives elsewhere.
    let node = root.join("other-node");
    touch(&node);
    let rt = resolve_in(Platform::Linux, &exe, Some(&root), Some(&node)).unwrap();
    assert_eq!(rt.node, node);
    let missing = resolve_in(Platform::Linux, &exe, Some(&root), Some(&root.join("nope")));
    assert!(missing.is_none(), "override must exist");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn paths_for_never_touches_disk() {
    // Pure resolver returns paths even when nothing exists.
    let rt = bundle::paths_for(Platform::MacOs, Path::new("/nope/Wingman.app/Contents/MacOS/w"), None, None);
    assert!(rt.dir.ends_with("Resources/pi"));
    let _ = pi_dir_for(Platform::Windows, Path::new("/x/wingman.exe"));
}
