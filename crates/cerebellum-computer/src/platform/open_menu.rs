//! While an application shows a menu, no key but Escape is sent to it.
//!
//! In an open menu the arrow keys and Return choose commands, and from any menu
//! of a macOS menu bar they reach the Apple menu, with Log Out and Shut Down in
//! it. A press on a menu item is checked by [`crate::app_state::menu`]; what a
//! key would choose can't be checked, so no such key is sent at all.
//!
//! The question is asked of the window list, not of accessibility. An open menu
//! is a window of its own on the pop-up menu layer, whether it belongs to the
//! menu bar, a context menu or a pop-up list, and one read without a permission
//! covers them all. The accessibility question names one menu bar title at a
//! time, waits for the application, and knows nothing of the other menus.

use super::process_event::ProcessEventRefusal;
use super::synthetic::{SyntheticAction, SyntheticKey, SyntheticKeyModifiers};

/// The reason word of a key that was not sent because a menu is open.
pub const MENU_OPEN: &str = "menu_open";

/// `kCGPopUpMenuWindowLevel`, the layer of every open macOS menu.
const POP_UP_MENU_LAYER: i64 = 101;

/// Whether an application shows a menu, from the layers of its on-screen
/// windows. Layers that can't be read count as an open menu.
pub fn shows_menu(layers: Option<&[i64]>) -> bool {
    layers.is_none_or(|layers| layers.contains(&POP_UP_MENU_LAYER))
}

/// What an open menu means for the events of one action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMenus {
    /// No press is sent while a menu is open.
    Refuse,
    /// The action is sent anyway: Escape closes a menu, and a pointer action
    /// has a check of its own.
    Allow,
}

impl OpenMenus {
    pub fn for_action(action: &SyntheticAction) -> Self {
        match action {
            SyntheticAction::KeyCombination {
                key: SyntheticKey::Escape,
                modifiers: SyntheticKeyModifiers::NONE,
            } => Self::Allow,
            SyntheticAction::KeyCombination { .. } | SyntheticAction::TypeText { .. } => {
                Self::Refuse
            }
            _ => Self::Allow,
        }
    }
}

/// The refusal for a key stopped by an open menu. The platforms name such a
/// cause in this variant's reason, which the audit record keeps.
pub fn menu_open_refusal() -> ProcessEventRefusal {
    ProcessEventRefusal::WindowServerUnreadable {
        reason: MENU_OPEN.to_owned(),
    }
}

#[cfg(test)]
mod tests;
