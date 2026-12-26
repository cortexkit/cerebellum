mod agent_cursor_source;
mod app_commands_review;
mod b1_s2_connector_evidence;
mod b1_s2_custody;
mod b1_s3_browser;
mod b1_s4_network;
mod b1_s5_coordinate;
mod b1_s6_authorization;
mod b2a_s10_admin;
mod b2a_s10_manifest;
mod b2a_s10_pin;
mod b2a_s7_journal;
mod b2b_s8_profile;
mod b2b_s9_custody;
mod browser_profile_custody;
mod browser_standing_grants;
mod c1_s6_integration;
mod computer_consent;
mod computer_cursor_arrival;
mod computer_element_actions;
mod computer_operator_apps;
mod computer_person_changes;
mod computer_read_state;
mod computer_result_schema;
mod computer_screen_lock;
mod computer_serving;
mod computer_synthetic;
mod computer_takeover;
mod crash_report_health;
mod disclaimed_binary_paths;
mod ignored_tests;
mod image_resolve_v2;
mod insulated_health;
#[cfg(target_os = "macos")]
mod keyboard_layout_copy;
#[cfg(not(windows))] // Needs Windows present/resume for the held handoff fixtures.
mod late_results;
mod launch_outcome_vocabulary;
mod mail_events;
mod no_reverse_lane;
mod no_runtime_output;
mod once_dispatch_token_site;
mod one_launch_nonce_reader;
mod one_lease_clock;
mod picture_text_review;
mod private_content_query_v2;
mod private_data_write_scan;
mod profile_root_rebind;
mod readers_review_binding;
mod readers_review_inventory;
mod refusal_texts;
mod review_copy_driver;
mod session_caller_admission;
mod shared_permissions;
mod support;
mod tests_never_headed;
#[cfg(windows)]
mod windows_program_info;

mod browser_fill_login;
mod browser_focus;

mod tool_catalog;

/// Whether this build has the review key of the Windows app identity reader. With
/// it, the production reader resolves the names of apps from what runs on this
/// computer, so a scripted list of running apps isn't asked.
fn windows_app_reader_bound() -> bool {
    cfg!(windows)
        && option_env!("CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION")
            .is_some_and(|revision| !revision.is_empty())
}
