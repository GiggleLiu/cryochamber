const MACOS_WORKFLOW: &str = include_str!("../../../.github/workflows/macos.yml");
const RELEASE_WORKFLOW: &str = include_str!("../../../.github/workflows/release.yml");
const MACOS_PLIST: &str = include_str!("../Info.plist");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");
const APP_CARGO: &str = include_str!("../Cargo.toml");

#[test]
fn macos_workflow_builds_and_verifies_arm64_dmg_and_zip() {
    assert!(MACOS_WORKFLOW.contains("cargo tauri build --bundles app"));
    assert!(MACOS_WORKFLOW.contains("codesign --force --deep --sign -"));
    assert!(MACOS_WORKFLOW.contains("codesign --verify --deep --strict"));
    assert!(MACOS_WORKFLOW.contains("hdiutil create -volname Cryochamber"));
    assert!(MACOS_WORKFLOW.contains("cryochamber-macos-arm64.dmg"));
    assert!(MACOS_WORKFLOW.contains("cryochamber-macos-arm64.app.zip"));
}

#[test]
fn release_workflow_supports_both_notarized_and_adhoc_macos_builds_and_rejects_partial_secrets() {
    assert!(RELEASE_WORKFLOW.contains("signing=adhoc"));
    assert!(RELEASE_WORKFLOW.contains("signing=notarized"));
    assert!(RELEASE_WORKFLOW.contains("Incomplete Apple signing configuration"));
    assert!(RELEASE_WORKFLOW.contains("xcrun stapler validate"));
    assert!(RELEASE_WORKFLOW.contains("codesign --force --deep --sign -"));
    assert!(RELEASE_WORKFLOW.contains("cryochamber-${{ github.ref_name }}-macos-arm64.dmg"));
    assert!(RELEASE_WORKFLOW.contains("cryochamber-${{ github.ref_name }}-macos-arm64.app.zip"));
}

#[test]
fn macos_bundle_declares_tray_feature_microphone_and_deep_links() {
    assert!(APP_CARGO.contains("tray-icon"));
    assert!(TAURI_CONF.contains("\"icons/icon.icns\""));
    assert!(MACOS_PLIST.contains("NSMicrophoneUsageDescription"));
    assert!(MACOS_PLIST.contains("<string>cryochamber</string>"));
}
