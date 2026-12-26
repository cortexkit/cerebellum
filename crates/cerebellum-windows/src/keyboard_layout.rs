//! What Windows says about keyboard layouts and their keys. A layout is passed
//! around as the number Windows gives it. One that isn't loaded has no keys.

use windows::core::Interface;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::TextServices::{
    CLSID_TF_InputProcessorProfiles, ITfInputProcessorProfileMgr, ITfInputProcessorProfiles,
    GUID_TFCAT_TIP_KEYBOARD, TF_INPUTPROCESSORPROFILE, TF_IPP_FLAG_ENABLED,
    TF_PROFILETYPE_INPUTPROCESSOR,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, MapVirtualKeyExW, ToUnicodeEx, VkKeyScanExW, HKL,
    MAPVK_VK_TO_VSC, VK_CAPITAL,
};

/// A virtual key and the modifiers that go with it, as `VkKeyScanExW` gives
/// them: 1 is Shift, 2 Control, 4 Alt, and layouts can have more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutKey {
    pub key: u8,
    pub modifiers: u8,
}

fn handle(layout: usize) -> HKL {
    layout as HKL
}

/// The layout a thread's keys go through. A thread without windows, and the
/// thread of a console window, have none that Windows would name.
pub fn thread_keyboard_layout(tid: u32) -> Option<usize> {
    if tid == 0 {
        // Zero would ask about the calling thread.
        return None;
    }
    // SAFETY: The call takes no pointers.
    let layout = unsafe { GetKeyboardLayout(tid) } as usize;
    (layout != 0).then_some(layout)
}

/// The key that makes `unit` on this layout. Windows names a key also for a
/// character that this key makes only together with the next one.
pub fn layout_key(layout: usize, unit: u16) -> Option<LayoutKey> {
    // SAFETY: The call takes no pointers, and an unknown layout has no keys.
    let [key, modifiers] = unsafe { VkKeyScanExW(unit, handle(layout)) }.to_le_bytes();
    (key != 0xFF).then_some(LayoutKey { key, modifiers })
}

/// The one UTF-16 unit this key makes without a modifier, while Caps Lock is
/// off. `None` for a key that makes nothing or several units, and for one that
/// waits for the next key, such as an accent.
pub fn key_character(layout: usize, key: u8) -> Option<u16> {
    // Without this flag, asking about an accent would leave it waiting for the
    // next key that this thread translates.
    const LEAVE_STATE_ALONE: u32 = 1 << 2;
    let nothing_held = [0_u8; 256];
    let mut units = [0_u16; 8];
    let key = u32::from(key);
    // SAFETY: Both buffers have the sizes that the call expects or is told.
    let count = unsafe {
        let scan = MapVirtualKeyExW(key, MAPVK_VK_TO_VSC, handle(layout));
        ToUnicodeEx(
            key,
            scan,
            nothing_held.as_ptr(),
            units.as_mut_ptr(),
            units.len() as i32,
            LEAVE_STATE_ALONE,
            handle(layout),
        )
    };
    (count == 1).then_some(units[0])
}

/// How many input methods the person has switched on for the language of this
/// layout. Windows tells which of them is in use only to the thread that
/// uses it. `None` if Windows doesn't say.
pub fn language_input_methods(layout: usize) -> Option<usize> {
    let language = layout as u16;
    // SAFETY: The interfaces stay on this thread, and `Next` gets a buffer for
    // one profile and a place for the number it filled.
    unsafe {
        let profiles: ITfInputProcessorProfiles =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER).ok()?;
        let all = profiles
            .cast::<ITfInputProcessorProfileMgr>()
            .ok()?
            .EnumProfiles(language)
            .ok()?;
        let mut switched_on = 0;
        loop {
            let mut profile = [TF_INPUTPROCESSORPROFILE::default()];
            let mut filled = 0;
            all.Next(&mut profile, &mut filled).ok()?;
            if filled == 0 {
                return Some(switched_on);
            }
            let [profile] = profile;
            if profile.dwProfileType == TF_PROFILETYPE_INPUTPROCESSOR
                && profile.catid == GUID_TFCAT_TIP_KEYBOARD
                && profile.dwFlags & TF_IPP_FLAG_ENABLED != 0
            {
                switched_on += 1;
            }
        }
    }
}

/// Whether Caps Lock is on.
pub fn caps_lock_on() -> bool {
    // SAFETY: GetKeyState takes only a virtual-key value.
    unsafe { GetKeyState(i32::from(VK_CAPITAL)) & 1 != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    /// Every key that the layout names for a plain letter makes that letter.
    #[test]
    fn windows_layout_names_the_keys_that_make_its_letters() {
        assert_eq!(thread_keyboard_layout(0), None);
        // SAFETY: The call takes no arguments.
        let own = thread_keyboard_layout(unsafe { GetCurrentThreadId() });
        let layout = own.expect("a thread of a session has a layout");
        let mut checked = 0;
        for unit in (b'a'..=b'z').map(u16::from) {
            let Some(found) = layout_key(layout, unit).filter(|found| found.modifiers == 0) else {
                continue;
            };
            assert_eq!(key_character(layout, found.key), Some(unit), "{found:?}");
            checked += 1;
        }
        eprintln!("checked {checked} letters on layout {layout:x}");
        assert_eq!(
            layout_key(layout, 0xD83D),
            None,
            "no key makes half an emoji"
        );
    }

    #[test]
    fn windows_input_methods_of_a_language_can_be_counted() {
        crate::keep_component_system_open().unwrap();
        // US English has none in a new account, and an answer is what counts.
        assert!(language_input_methods(0x0409_0409).is_some());
    }
}
