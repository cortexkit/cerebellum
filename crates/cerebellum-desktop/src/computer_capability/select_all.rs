//! Select All can use an accessibility range without taking the person's focus.

use super::*;
use cerebellum_computer::app_state::source::ElementActionError;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::activity::Detail;
use cerebellum_core::config::AppUse;

impl<B, D> ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    pub(super) async fn try_semantic_select_all(
        &self,
        parsed: &ParsedSynthetic,
        grant: &ProcessGrant,
        identity: &JournalIdentity,
        app_services: &Arc<Apps>,
        work: &quarantine::CallWork,
    ) -> Option<Value> {
        if !matches!(&parsed.action, SyntheticAction::KeyCombination { key: SyntheticKey::A, modifiers }
                if modifiers.command && !modifiers.shift && !modifiers.control && !modifiers.option && !modifiers.windows)
            || AppUse::Background != app_use::call_mode().unwrap_or(AppUse::Background)
            || self
                .app_state_source
                .frontmost_pid()
                .is_none_or(|pid| pid == grant.pid)
        {
            return None;
        }
        let source = self.app_state_source.clone();
        let grant = grant.clone();
        let identity = identity.clone();
        let sessions = app_services.app_state_sessions().clone();
        let name = app_services.application_name(&grant);
        let work = work.clone();
        let background_lock = self.self_fronting_lock(true);
        let effects = element_actions::ElementEffects::new(
            work.clone(),
            work.gate_for(&grant),
            identity.witness.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let _ax = work.bound_ax();
            let focus = match keystrokes::read_target_focus(source.as_ref(), &grant) {
                Ok(Some(focus)) => focus,
                Ok(None) => return None,
                Err(refusal) => return Some(keystrokes::refused_before_posting(refusal.reply())),
            };
            let facts = match source.element_facts(&focus.handle) {
                Ok(facts) if facts.pid.is_none_or(|pid| pid == grant.pid) && !facts.is_secure() => facts,
                _ => return Some(keystrokes::refused_before_posting(keystrokes::FocusRefusal::Unreadable.reply())),
            };
            if !matches!(facts.role.as_deref(), Some("AXTextField" | "AXTextArea" | "AXComboBox")) {
                return None;
            }
            let length = focus.before.as_ref()?.encode_utf16().count();
            match element_actions::person_check_before_action(source.as_ref(), &sessions, &identity.conversation_key, &grant, ActsOn::Focus) {
                Ok(element_actions::PersonCheck::Changed(change)) => return Some(keystrokes::refused_before_posting(element_actions::state_changed_by_person_reply(&name, change))),
                Ok(element_actions::PersonCheck::Unreadable) => return Some(keystrokes::refused_before_posting(element_actions::person_change_unreadable_reply())),
                Err(()) => return Some(keystrokes::refused_before_posting(json!({"outcome":"observer_unavailable","reason":"hardware_input_observer_unavailable","remedy":"The input watcher could not confirm whether the person used this app. Nothing was selected. Call read_state before you try again."}))),
                _ => {}
            }
            let mut seen = SeenMarks::read(source.as_ref(), &grant);
            seen.after_agent_input = true;
            if let Err(reply) = element_actions::adopt(source.as_ref(), &sessions, &identity.conversation_key, &grant, &focus.handle) {
                return Some(keystrokes::refused_before_posting(reply));
            }
            let arm = action_effects::ActionEffects::before(source.as_ref(), &grant)
                .arm_background(background_lock.as_ref(), &work, &grant);
            let selection = match effects.run(Detail::Element(element_actions::activity_role(&facts)), |leave| {
                let select = || element_actions::select_range(leave, source.as_ref(), &focus.handle, (0, length));
                match &arm {
                    Some(arm) => arm.sending_ax(select),
                    None => select(),
                }
            }) {
                Ok(selection) => selection,
                Err(reply) => return Some(keystrokes::refused_before_posting(reply)),
            };
            // The setter checks the range attribute's own settability. An
            // accepted setter with an unreadable result must never fall through
            // to a chord that would bring the application forward.
            let result = match selection {
                Err(ElementActionError::Unsupported | ElementActionError::UnsupportedOnPlatform | ElementActionError::Gone) => None,
                Ok(()) => match source.selected_range(&focus.handle) {
                    Ok(Some((0, selected))) if selected == length => match source.text_value(&focus.handle) {
                        Ok(Some(value)) if value.encode_utf16().count() == length => Some(true),
                        Ok(_) => None,
                        Err(_) => Some(false),
                    },
                    Ok(_) => None,
                    Err(_) => Some(false),
                },
                Err(_) => Some(false),
            };
            let outcome = match result { Some(true) => "completed", Some(false) => "delivery_unconfirmed", None => "dispatch_failed" };
            result.map(|confirmed| {
                if confirmed { sessions.remember_seen(&identity.conversation_key, &grant, seen); }
                let mut reply = json!({"outcome":outcome,"effect_status":if confirmed {"effect_observed"} else {"effect_indeterminate"},"target_fronted":false,"containment_rung":"semantic_element","posts_returned":0});
                if !confirmed {
                    reply["remedy"] = json!("The selection was requested, but its result could not be read. Nothing was posted or brought forward. Selecting all again is safe; retry if needed.");
                }
                reply
            })
        }).await.unwrap_or_else(|_| Some(json!({"outcome":"delivery_unconfirmed","effect_status":"effect_indeterminate","target_fronted":false,"containment_rung":"semantic_element","posts_returned":0,"remedy":"The selection result could not be read. No keys were sent, and the app stayed in the background. You can select all again."})))
    }
}
