#!/usr/bin/env bash
# Give each native wire test its own authenticated X server.
set -euo pipefail
if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ]]; then
    if [[ ${CK_X11_FIXTURE_LOCAL:-} != 1 ]]; then
        echo 'X11 keyboard tests require the private fixture runner.' >&2
        exit 2
    fi
fi

work=$(mktemp -d /tmp/ck-x11-keyboard.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
features=()
if [[ ${CK_X11_KEYBOARD_DESK_PROBE:-} == 1 ]]; then features=(--features desk-probe); fi
cargo test --locked -p cerebellum --lib --no-run --message-format=json "${features[@]}" >"$work/artifacts"
binary=$(python3 - "$work/artifacts" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as log:
    artifacts = [entry for line in log if (entry := json.loads(line)).get("executable")]
(binary,) = [entry["executable"] for entry in artifacts
             if entry["target"]["name"] == "cerebellum" and entry["profile"]["test"]]
print(binary)
PY
)
cp -- "$binary" "$work/keyboard-fixture"

prefix=computer_capability::linux::semantic_tests::keyboard_tests::
tests=(
    native_x11_keyboard_matrix
    native_x11_keyboard_matrix_late_front_misses_restore
    native_x11_late_front_restores_after_none_before_cutoff
    native_x11_late_front_rejects_a_core_only_focus_excursion
    native_x11_late_front_same_user_core_only_residual
    native_x11_late_front_rejects_a_second_none
    native_x11_late_front_keeps_coverage_at_the_front_cutoff
    native_x11_late_front_keeps_coverage_at_the_settle_cutoff
    native_x11_late_front_rejects_none_with_previous_unmapped
    native_x11_late_front_leaves_focus_alone_after_motion
    native_x11_late_front_leaves_focus_alone_after_button_input
    native_x11_late_front_yields_to_a_new_request_for_target_xid
    native_x11_unfronted_read_stops_the_live_watch
    native_x11_binding_during_revalidation_stops_the_return_write
    native_x11_late_front_checks_cancellation_inside_the_grab
    native_x11_late_front_records_an_early_observer_disconnect
    native_x11_late_front_leaves_focus_alone_after_person_input
    native_x11_late_front_leaves_focus_alone_after_a_third_window
    native_x11_late_front_never_restores_a_destroyed_window
    native_x11_late_front_yields_to_a_new_request_for_previous_xid
    native_x11_settle_rejects_a_second_none_before_target
    native_x11_settle_hands_a_clean_none_landing_to_the_watcher
    native_x11_confirmed_front_after_none_hands_restore_to_the_watcher
    native_x11_keyboard_clear_before_grab_never_restores_synchronously
    native_x11_sync_restore_refuses_unmapped_previous_window
    native_x11_sync_restore_discloses_unreadable_previous_window
    native_x11_sync_restore_requires_keyboard_focus_on_the_previous_window
    native_x11_settle_target_read_requires_keyboard_focus_on_the_target
    native_x11_empty_active_window_restores_from_keyboard_focus
    native_x11_none_after_the_return_request_hands_off
    native_x11_cleanup_never_releases_a_key_it_did_not_post
    native_x11_cleanup_never_releases_a_down_it_never_wrote
    native_x11_restore_confirmation_uses_one_consistent_snapshot
    native_x11_failed_restore_drain_is_not_reported_as_the_person
    native_x11_person_input_in_the_request_drain_stops_the_return
    native_x11_session_change_before_the_return_request_stops_it
    native_x11_return_request_needs_keyboard_focus_on_the_target
    native_x11_failed_return_request_snapshot_hands_off
    native_x11_none_before_a_failed_confirmation_snapshot_reaches_the_watch
    native_x11_sent_return_with_a_dead_confirmation_wire_names_both_windows
    native_x11_restored_needs_the_confirmation_wait_still_open
    native_x11_restack_rechecks_the_session_before_its_deadline
    native_x11_grab_safe_session_recheck_rereads_the_published_serial
    native_x11_restored_rechecks_the_session_first
    native_x11_late_restored_rechecks_the_session_first
    native_x11_unreadable_previous_record_in_the_request_snapshot_hands_off
    native_x11_late_restored_checks_cancellation_after_the_session_recheck
    native_x11_late_restore_observes_input_in_the_post_send_drain
    native_x11_last_holder_releases_window_selection_after_drain_deadline
    native_x11_background_field_receives_keys_only_after_activation
    native_x11_keyboard_bracket_reuses_preflight_session_until_restore
    native_x11_background_password_is_refused_and_restored
    native_x11_background_unreadable_focus_is_refused_and_restored
    native_x11_background_focus_read_spends_the_fronting_bound
    native_x11_background_typing_admits_thirty_characters
    native_x11_overlong_text_refuses_before_fronting_or_posting
    native_x11_confirmed_history_classifies_before_grab_but_refuses_a_stalled_recheck
    native_x11_pipelines_the_no_collection_qt_focus_walk_before_the_first_grab
    native_x11_get_extents_can_make_an_app_x_round_trip
    native_x11_app_finishes_x_work_between_typing_grabs
    native_x11_chord_lets_the_app_finish_x_work_after_a_down
    native_x11_typing_retries_when_app_is_doing_x_work
    native_x11_typing_refuses_after_three_busy_retries
    native_x11_first_floor_retries_before_grabbing
    native_x11_chord_busy_retries_release_the_held_modifier
    native_x11_typing_refuses_focus_change_during_retry_gap
    native_x11_ordered_atspi_focus_event_stops_the_next_tap
    native_x11_atspi_role_change_without_event_stops_the_next_tap
    native_x11_new_payment_ancestor_without_focus_signal_refuses_first_down
    native_x11_new_payment_attribute_refuses_next_chord_down
    native_x11_pre_grab_floor_refuses_announced_state_change
    native_x11_pre_grab_floor_refuses_announced_reparent
    native_x11_pre_grab_floor_posts_for_unchanged_field
    native_x11_attribute_change_after_the_attribute_read_refuses_the_down
    native_x11_children_change_on_a_walked_branch_refuses_the_down
    native_x11_floor_change_after_the_under_grab_drain_withholds_the_down
    native_x11_legacy_focus_after_the_drain_withholds_the_down
    native_x11_qt_other_window_activation_after_the_drain_withholds_the_down
    native_x11_unconfirmed_atspi_listener_refuses_before_fronting
    native_x11_late_peer_stops_typing_on_both_focus_walks
    native_x11_keyboard_refuses_an_unattributed_registry_peer
    native_x11_keyboard_refuses_an_unreadable_singleton_toolkit
    native_x11_active_typing_still_confirms_a_text_change
    native_x11_active_typing_accepts_unset_atspi_window_active
    native_x11_refuses_extents_in_sibling_toplevel
    native_x11_refuses_ambiguous_toplevels_without_screen_position
    native_x11_types_in_only_mapped_toplevel_without_screen_position
    native_x11_refuses_embedded_child_on_a_second_x_client
    native_x11_releases_the_key_without_rereading_accessibility
    native_x11_collection_requires_one_non_sensitive_focus_and_falls_back_on_error
    native_x11_exact_focus_refuses_two_focused_accessibles
    native_x11_qt_requires_a_confirmed_focus_anchor
    native_x11_qt_anchor_types_into_the_focused_editor
    native_x11_same_process_qt_gtk_window_union
    native_x11_same_name_different_process_stays_ambiguous
    native_x11_qt_anchor_refuses_stale_or_ambiguous_focus
    native_x11_qt_anchor_refuses_secure_ancestors_and_editors
    native_x11_qt_anchor_rechecks_the_editor_before_grab
    native_x11_qt_walk_classifies_a_silent_payment_change_after_uniqueness
    native_x11_qt_walk_drains_an_announced_state_change_before_classification
    native_x11_qt_anchor_refuses_a_new_focus_event_under_grab
    native_x11_gtk_still_requires_exactly_one_focused_accessible
    native_x11_exact_focus_refuses_sibling_before_accessibility_read
    native_x11_exact_focus_refuses_a_move_while_reading_accessibility
    native_x11_focus_history_refuses_away_and_back_during_classification
    native_x11_history_refuses_active_property_changes_without_core_focus_change
    native_x11_grab_refuses_focus_move_after_last_pre_grab_check
    native_x11_grab_refuses_window_geometry_changed_since_extents
    native_x11_second_grab_requires_the_original_window_geometry
    native_x11_grab_refuses_same_window_password_switch_and_restores
    native_x11_stalled_atspi_revalidation_never_grabs_or_posts
    native_x11_grab_panic_disconnects_and_releases_the_server
    native_x11_policy_refusal_with_unconfirmed_ungrab_disconnects
    native_x11_stalled_read_restores_only_if_ungrab_is_confirmed
    native_x11_fatal_observer_read_after_ungrab_is_observation_only
    native_x11_cancel_after_down_still_releases_on_the_retained_wire
    native_x11_cutoff_after_down_still_releases_on_the_retained_wire
    native_x11_cutoff_reached_after_admission_withholds_the_down
    native_x11_does_not_grab_when_next_tap_cannot_fit
    native_x11_cutoff_during_keyboard_state_request_keeps_observer_and_restores
    native_x11_later_unit_past_cutoff_releases_then_restores
    native_x11_session_switch_after_down_does_not_redirect_releases
    native_x11_grab_finishes_a_balanced_chord_before_the_next_unit
    native_x11_two_conversations_and_two_processes_serialize_the_seat
    native_x11_reused_xid_is_never_reactivated_or_typed_into
    native_x11_observer_reconnect_resets_idle_after_an_admitted_post
    native_x11_cleanup_is_unknown_while_a_second_device_holds_the_key
    native_x11_unconfirmed_second_device_release_prevents_restore
    native_x11_foreign_focused_child_is_refused_before_any_post
    native_x11_late_core_active_grab_refuses_before_posts
    native_x11_late_core_passive_ancestor_grab_refuses_modifier_down
    native_x11_late_xi2_grab_on_intermediate_delivery_window_refuses
    native_x11_late_legacy_passive_grab_refuses_before_posts
    native_x11_late_xi2_active_grab_refuses_before_posts
    native_x11_late_legacy_active_grab_refuses_before_posts
    native_x11_pointer_over_foreign_child_refuses_before_posts
    native_x11_focus_with_a_mapped_child_refuses_whatever_the_pointer
    native_x11_route_change_after_post_reports_unknown_and_releases
    native_x11_later_chord_probe_refusal_releases_the_modifier
    native_x11_numlock_grab_modifier_subset_refuses_before_posts
    native_x11_caps_lock_does_not_change_planned_case
    native_x11_real_same_group_map_change_aborts_after_the_first_post
)
if ((${#features[@]})); then tests+=(native_x11_desk_trace_measures_focus_posts_and_confirmations); fi
if (($#)); then
    for requested in "$@"; do
        if [[ " ${tests[*]} " != *" $requested "* ]]; then
            printf 'Unknown fixture test: %s\n' "$requested" >&2
            exit 2
        fi
    done
    tests=("$@")
fi

failed=0
for test in "${tests[@]}"; do
    mode=single
    case "$test" in
        native_x11_two_conversations_and_two_processes_serialize_the_seat|native_x11_foreign_focused_child_is_refused_before_any_post|native_x11_same_name_different_process_stays_ambiguous) mode=peer ;;
    esac
    mkdir -m 700 "$work/$test"
    # xauth needs the inherited environment, but neither client uses an
    # inherited display: the display is set by this fresh xvfb-run.
    if ! xvfb-run -a bash -c '
        set -euo pipefail
        export CK_X11_KEYBOARD_DISPLAY="$DISPLAY" CK_X11_KEYBOARD_PEER="$2"
        peer=
        cleanup() {
            if [[ -n "$peer" ]]; then kill "$peer" 2>/dev/null || true; wait "$peer" 2>/dev/null || true; fi
        }
        trap cleanup EXIT
        trap "exit 1" HUP INT TERM
        if [[ $5 == peer ]]; then
            "$1" --ignored --exact "$4" >"$2/peer.log" 2>&1 &
            peer=$!
        fi
        "$1" --ignored --exact "$3"
        if [[ -n "$peer" ]]; then wait "$peer"; peer=; fi
    ' _ "$work/keyboard-fixture" "$work/$test" "$prefix$test" "${prefix}x11_keyboard_peer_fixture" "$mode"; then
        if [[ -f "$work/$test/peer.log" ]]; then
            while IFS= read -r line; do printf '%s\n' "$line" >&2; done <"$work/$test/peer.log"
        fi
        failed=1
    fi
done
exit "$failed"
