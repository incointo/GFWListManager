fn main() {
    let manifest = tauri_build::AppManifest::new().commands(&[
        "load_list",
        "choose_v2rayn_folder",
        "disconnect_v2rayn",
        "preview_inputs",
        "select_unified_import",
        "repreview_import_text",
        "clear_import_session",
        "export_entries",
        "list_routing_groups",
        "export_routing_group",
        "import_routing_group",
        "undo_routing_group_import",
        "select_target_rule",
        "list_profile_import_rules",
        "apply_list",
        "restore_previous",
        "check_runtime_status",
        "enable_hot_reload",
        "disable_hot_reload",
        "set_auto_restart",
        "restart_v2rayn",
        "initialize_binding",
        "reveal_binding",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("failed to generate Tauri build configuration");
}
