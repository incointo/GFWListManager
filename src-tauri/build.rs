fn main() {
    let manifest = tauri_build::AppManifest::new().commands(&[
        "load_list",
        "choose_v2rayn_folder",
        "disconnect_v2rayn",
        "preview_inputs",
        "select_v2rayn_import",
        "select_target_rule",
        "list_profile_import_rules",
        "apply_list",
        "restore_previous",
        "initialize_binding",
        "reveal_binding",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("failed to generate Tauri build configuration");
}
