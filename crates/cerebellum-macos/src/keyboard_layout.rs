//! Raw readings of the person's keyboard layout and of an application's
//! window layers. What either means for a key press is decided by the caller.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFArray, CFData, CFDictionary, CFNumber, CFPreferencesAppSynchronize,
    CFPreferencesCopyAppValue, CFRetained, CFString, CFType,
};
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};

type InputSource = CFType;

/// Command, Shift, Option and Control, each up or down.
pub const LAYOUT_STATES: usize = 16;
pub const LAYOUT_KEY_CODES: usize = 128;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyInputSourceID: NonNull<CFString>;
    static kTISPropertyUnicodeKeyLayoutData: NonNull<CFString>;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> Option<NonNull<InputSource>>;
    fn TISCreateInputSourceList(
        properties: &CFDictionary,
        include_all_installed: u8,
    ) -> Option<NonNull<CFArray>>;
    fn TISGetInputSourceProperty(source: &InputSource, key: NonNull<CFString>) -> *const c_void;
    #[cfg(feature = "desk-probe")]
    fn TISEnableInputSource(source: &InputSource) -> i32;
    #[cfg(feature = "desk-probe")]
    fn TISSelectInputSource(source: &InputSource) -> i32;
    #[cfg(feature = "desk-probe")]
    fn TISDisableInputSource(source: &InputSource) -> i32;
    fn LMGetKbdType() -> u8;
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn UCKeyTranslate(
        layout: *const u8,
        key_code: u16,
        action: u16,
        modifier_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        maximum_length: usize,
        length: *mut usize,
        characters: *mut u16,
    ) -> i32;
}

/// The identifier of the layout the person types with now, such as
/// `com.apple.keylayout.French`, from the setting macOS keeps for it.
///
/// Callable from any thread. The Text Input Source functions are not: they may
/// run only on the main thread, and in a process whose main thread runs no
/// event loop they keep naming the layout that was in use at the first call.
pub fn keyboard_layout_identifier() -> Option<String> {
    let domain = CFString::from_static_str("com.apple.HIToolbox");
    // Without this, the process keeps the value of its first read.
    CFPreferencesAppSynchronize(&domain);
    let key = CFString::from_static_str("AppleCurrentKeyboardLayoutInputSourceID");
    let value = CFPreferencesCopyAppValue(&key, &domain)?;
    Some(value.downcast_ref::<CFString>()?.to_string())
}

/// What each key types in one layout: a UTF-16 unit for each of
/// [`LAYOUT_KEY_CODES`] key codes in each of [`LAYOUT_STATES`] modifier states,
/// zero where the key types nothing or more than one unit. The state is the
/// outer index, with Command as bit 0, Shift 1, Option 2 and Control 3.
///
/// `identifier` names the layout; `None` reads the current one. Answers `None`
/// off the main thread, where the system functions used here can crash. Only a
/// process that has just started sees the current layout and keyboard type.
pub fn keyboard_layout_characters(identifier: Option<&str>) -> Option<Vec<u16>> {
    if crate::macos::is_off_main_thread() {
        return None;
    }
    let source = match identifier {
        // An enabled layout is found without reading every installed one.
        Some(identifier) => {
            input_source(identifier, false).or_else(|| input_source(identifier, true))?
        }
        // SAFETY: on the main thread; a Copy function returns an owned object.
        None => unsafe { CFRetained::from_raw(TISCopyCurrentKeyboardLayoutInputSource()?) },
    };
    // SAFETY: the source is alive, and this property is a CFData that it owns.
    let data = unsafe {
        let data = TISGetInputSourceProperty(&source, kTISPropertyUnicodeKeyLayoutData);
        CFRetained::retain(NonNull::new(data.cast_mut().cast::<CFData>())?)
    };
    // SAFETY: takes no arguments and returns the type of the last used keyboard.
    let keyboard_type = u32::from(unsafe { LMGetKbdType() });
    const KEY_DOWN: u16 = 0;
    const NO_DEAD_KEYS: u32 = 1;
    let mut characters = Vec::with_capacity(LAYOUT_STATES * LAYOUT_KEY_CODES);
    for state in 0..LAYOUT_STATES as u32 {
        // The high byte of the Carbon event modifiers: Command 0x01,
        // Shift 0x02, Option 0x08, Control 0x10.
        let modifiers = (state & 0b11) | (state & 0b1100) << 1;
        for key_code in 0..LAYOUT_KEY_CODES as u16 {
            let mut typed = [0_u16; 4];
            let mut length = 0;
            let mut dead_keys = 0;
            // SAFETY: `data` holds the layout and outlives the call; every out
            // pointer is a live local and `typed` holds the stated length.
            let status = unsafe {
                UCKeyTranslate(
                    data.byte_ptr(),
                    key_code,
                    KEY_DOWN,
                    modifiers,
                    keyboard_type,
                    NO_DEAD_KEYS,
                    &mut dead_keys,
                    typed.len(),
                    &mut length,
                    typed.as_mut_ptr(),
                )
            };
            characters.push(if status == 0 && length == 1 {
                typed[0]
            } else {
                0
            });
        }
    }
    Some(characters)
}

/// The input source with this identifier. Main thread only.
fn input_source(identifier: &str, all_installed: bool) -> Option<CFRetained<InputSource>> {
    let value = CFString::from_str(identifier);
    // SAFETY: called on the main thread; the constant and the created list are
    // valid objects, and the list holds input sources.
    unsafe {
        let properties = CFDictionary::<CFString, CFString>::from_slices(
            &[kTISPropertyInputSourceID.as_ref()],
            &[&*value],
        );
        let list = TISCreateInputSourceList(properties.as_opaque(), all_installed.into())?;
        let list = CFRetained::from_raw(list.cast::<CFArray<InputSource>>());
        list.get(0)
    }
}

/// Whether the layout is in the person's input menu; main thread only.
#[cfg(feature = "desk-probe")]
pub fn keyboard_layout_is_enabled_for_probe(identifier: &str) -> bool {
    !crate::macos::is_off_main_thread() && input_source(identifier, false).is_some()
}

/// Make a layout the current one for the whole login session, and take
/// `disable` out of the input menu. For a desk probe that gives the person's
/// own layout back afterwards; main thread only.
#[cfg(feature = "desk-probe")]
pub fn select_keyboard_layout_for_probe(identifier: &str, disable: Option<&str>) -> bool {
    if crate::macos::is_off_main_thread() {
        return false;
    }
    let selected = input_source(identifier, true).is_some_and(|source| {
        // SAFETY: on the main thread with a live input source.
        unsafe { TISEnableInputSource(&source) == 0 && TISSelectInputSource(&source) == 0 }
    });
    let disabled = disable.is_none_or(|identifier| {
        // SAFETY: as above.
        input_source(identifier, false)
            .is_none_or(|source| unsafe { TISDisableInputSource(&source) == 0 })
    });
    selected && disabled
}

/// The window-server layer of every on-screen window the process owns. Needs
/// no permission. `None` when the window server gives no list or an entry
/// without an owner or layer: that says nothing about this process's windows.
pub fn on_screen_window_layers(pid: u32) -> Option<Vec<i64>> {
    let windows = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0)?;
    // SAFETY: the window list is documented as an array of dictionaries keyed
    // by strings; the cast only names that element type for reading.
    let windows: &CFArray<CFDictionary<CFString, CFType>> = unsafe { windows.cast_unchecked() };
    // Every session shows some window, at least the menu bar.
    if windows.is_empty() {
        return None;
    }
    let owner_key = CFString::from_static_str("kCGWindowOwnerPID");
    let layer_key = CFString::from_static_str("kCGWindowLayer");
    let mut layers = Vec::new();
    for window in windows.iter() {
        let number = |key: &CFString| -> Option<i64> {
            window.get(key)?.downcast::<CFNumber>().ok()?.as_i64()
        };
        if number(&owner_key)? == i64::from(pid) {
            layers.push(number(&layer_key)?);
        }
    }
    Some(layers)
}
