const MACOS_WORKFLOW: &str = include_str!("../../../.github/workflows/macos.yml");
const RELEASE_WORKFLOW: &str = include_str!("../../../.github/workflows/release.yml");
const MACOS_PLIST: &str = include_str!("../Info.plist");
const ENTITLEMENTS: &str = include_str!("../Entitlements.plist");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");
const APP_CARGO: &str = include_str!("../Cargo.toml");

#[test]
fn macos_workflow_builds_verifies_entitlements_and_covers_console_and_pushes() {
    assert!(MACOS_WORKFLOW.contains("cargo tauri build --bundles app"));
    assert!(MACOS_WORKFLOW.contains(
        "codesign --force --deep --sign - --entitlements app/src-tauri/Entitlements.plist"
    ));
    assert!(MACOS_WORKFLOW.contains("codesign --verify --deep --strict"));
    assert!(MACOS_WORKFLOW.contains("com.apple.security.device.audio-input"));
    assert!(MACOS_WORKFLOW.contains("hdiutil create -volname Cryochamber"));
    assert!(MACOS_WORKFLOW.contains("cryochamber-macos-arm64.dmg"));
    assert!(MACOS_WORKFLOW.contains("cryochamber-macos-arm64.app.zip"));
    assert!(MACOS_WORKFLOW
        .contains("app console .github/workflows/macos.yml .github/workflows/release.yml"));
    assert!(MACOS_WORKFLOW.contains("BEFORE_SHA"));
}

#[test]
fn release_workflow_supports_both_notarized_and_adhoc_macos_builds_and_rejects_partial_secrets() {
    assert!(RELEASE_WORKFLOW.contains("signing=adhoc"));
    assert!(RELEASE_WORKFLOW.contains("signing=notarized"));
    assert!(RELEASE_WORKFLOW.contains("Incomplete Apple signing configuration"));
    assert!(RELEASE_WORKFLOW.contains("xcrun stapler validate"));
    assert!(RELEASE_WORKFLOW.contains(
        "codesign --force --deep --sign - --entitlements app/src-tauri/Entitlements.plist"
    ));
    assert!(RELEASE_WORKFLOW.contains("com.apple.security.device.audio-input"));
    assert!(RELEASE_WORKFLOW.contains("cryochamber-${{ github.ref_name }}-macos-arm64.dmg"));
    assert!(RELEASE_WORKFLOW.contains("cryochamber-${{ github.ref_name }}-macos-arm64.app.zip"));
}

#[test]
fn macos_bundle_declares_tray_entitlements_microphone_and_deep_links() {
    assert!(APP_CARGO.contains("tray-icon"));
    assert!(TAURI_CONF.contains("\"icons/icon.icns\""));
    assert!(TAURI_CONF.contains("\"entitlements\": \"Entitlements.plist\""));
    assert!(ENTITLEMENTS.contains("com.apple.security.device.audio-input"));
    assert!(MACOS_PLIST.contains("NSMicrophoneUsageDescription"));
    assert!(MACOS_PLIST.contains("<string>cryochamber</string>"));
}
