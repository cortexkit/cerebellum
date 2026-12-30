//! Raw readings of the person's keyboard layout and of an application's
//! window layers. What either means for a key press is decided by the caller.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFPreferencesAppSynchronize,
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
    static kTISPropertyInputSourceType: NonNull<CFString>;
    static kTISPropertyInputSourceCategory: NonNull<CFString>;
    static kTISPropertyInputSourceIsEnableCapable: NonNull<CFString>;
    static kTISTypeKeyboardLayout: NonNull<CFString>;
    static kTISCategoryKeyboardInputSource: NonNull<CFString>;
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

/// Whether macOS switches by itself to the input source a document was last used
/// with: "Automatically switch to a document's input source" in System
/// Settings. `None` when the setting is missing or has another form.
///
/// Apple documents neither the preference nor a function that answers this.
pub fn input_source_follows_document() -> Option<bool> {
    let domain = CFString::from_static_str("com.apple.HIToolbox");
    CFPreferencesAppSynchronize(&domain);
    let key = CFString::from_static_str("AppleGlobalTextInputProperties");
    let properties = CFPreferencesCopyAppValue(&key, &domain)?;
    let properties = properties.downcast_ref::<CFDictionary>()?;
    // SAFETY: a dictionary in a preference file has strings as its keys and
    // property list objects as its values.
    let properties: &CFDictionary<CFString, CFType> = unsafe { properties.cast_unchecked() };
    let value = properties.get(&CFString::from_static_str(
        "TextInputGlobalPropertyPerContextInput",
    ))?;
    if let Some(value) = value.downcast_ref::<CFBoolean>() {
        return Some(value.as_bool());
    }
    Some(value.downcast_ref::<CFNumber>()?.as_i64()? != 0)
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
    characters_of(&source)
}

/// What each key types in every layout of the person's input menu, each as
/// [`keyboard_layout_characters`] gives it. An input method isn't a layout
/// itself and is not in the list: see [`input_method_layout_characters`].
/// `None` off the main thread, for more than `maximum` layouts, and when one of
/// them can't be read.
pub fn enabled_keyboard_layout_characters(maximum: usize) -> Option<Vec<Vec<u16>>> {
    if crate::macos::is_off_main_thread() {
        return None;
    }
    // SAFETY: on the main thread, and both constants are valid strings.
    let layouts = unsafe {
        input_sources(
            &[(
                kTISPropertyInputSourceType.as_ref(),
                kTISTypeKeyboardLayout.as_ref(),
            )],
            false,
        )?
    };
    if layouts.len() > maximum {
        return None;
    }
    layouts
        .iter()
        .map(|layout| characters_of(&layout))
        .collect()
}

/// Whether the person's input menu has a source for typing that isn't a keyboard
/// layout, such as Pinyin. The character viewer and other palettes don't count.
/// `None` off the main thread and when macOS gives no list.
pub fn input_method_is_enabled() -> Option<bool> {
    if crate::macos::is_off_main_thread() {
        return None;
    }
    // SAFETY: on the main thread, and the constants are valid strings.
    let (typing, layouts) = unsafe {
        let category: (&CFString, &CFType) = (
            kTISPropertyInputSourceCategory.as_ref(),
            kTISCategoryKeyboardInputSource.as_ref(),
        );
        let layout: (&CFString, &CFType) = (
            kTISPropertyInputSourceType.as_ref(),
            kTISTypeKeyboardLayout.as_ref(),
        );
        (
            input_sources(&[category], false)?,
            input_sources(&[category, layout], false)?,
        )
    };
    Some(typing.len() > layouts.len())
}

/// What each key types in the US layout and in every installed layout that
/// macOS doesn't let a person put into the input menu, each as
/// [`keyboard_layout_characters`] gives it. macOS ships those layouts for its
/// input methods, which type with them: Pinyin with `PinyinKeyboard`, for one.
///
/// `None` off the main thread, for more than `maximum` layouts, when one of
/// them can't be read, and when there is none besides the US layout.
pub fn input_method_layout_characters(maximum: usize) -> Option<Vec<Vec<u16>>> {
    if crate::macos::is_off_main_thread() {
        return None;
    }
    // SAFETY: on the main thread, and the constants are valid strings.
    let layouts = unsafe {
        input_sources(
            &[
                (
                    kTISPropertyInputSourceType.as_ref(),
                    kTISTypeKeyboardLayout.as_ref(),
                ),
                (
                    kTISPropertyInputSourceIsEnableCapable.as_ref(),
                    CFBoolean::new(false),
                ),
            ],
            true,
        )?
    };
    if layouts.is_empty() || layouts.len() >= maximum {
        return None;
    }
    std::iter::once(input_source("com.apple.keylayout.US", true)?)
        .chain(layouts.iter())
        .map(|layout| characters_of(&layout))
        .collect()
}

/// What each key types in this layout. Main thread only.
fn characters_of(source: &InputSource) -> Option<Vec<u16>> {
    // SAFETY: the source is alive, and this property is a CFData that it owns.
    let data = unsafe {
        let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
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
    // SAFETY: the constant is a valid string.
    let property = unsafe { kTISPropertyInputSourceID.as_ref() };
    input_sources(
        &[(property, &CFString::from_str(identifier))],
        all_installed,
    )?
    .get(0)
}

/// The input sources that have all of these properties. Main thread only.
fn input_sources(
    properties: &[(&CFString, &CFType)],
    all_installed: bool,
) -> Option<CFRetained<CFArray<InputSource>>> {
    let (names, values): (Vec<_>, Vec<_>) = properties.iter().copied().unzip();
    let properties = CFDictionary::<CFString, CFType>::from_slices(&names, &values);
    // SAFETY: called on the main thread; the created list is an array of input
    // sources, and a Create function returns an owned object.
    unsafe {
        let list = TISCreateInputSourceList(properties.as_opaque(), all_installed.into())?;
        Some(CFRetained::from_raw(list.cast::<CFArray<InputSource>>()))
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

/// The process and application name of every window the window server lists,
/// also of windows that aren't on screen. Needs no permission, and reads no
/// titles or content. Actions that send input use it instead of
/// ScreenCaptureKit's list, which fails without Screen Recording and makes
/// macOS ask the person for it. `None` when the window server gives no list
/// or an entry without an owner.
pub fn window_owners() -> Option<Vec<(u32, String)>> {
    let windows = CGWindowListCopyWindowInfo(CGWindowListOption::OptionAll, 0)?;
    // SAFETY: the window list is documented as an array of dictionaries keyed
    // by strings; the cast only names that element type for reading.
    let windows: &CFArray<CFDictionary<CFString, CFType>> = unsafe { windows.cast_unchecked() };
    // Every session has some window, at least the menu bar.
    if windows.is_empty() {
        return None;
    }
    let pid_key = CFString::from_static_str("kCGWindowOwnerPID");
    let name_key = CFString::from_static_str("kCGWindowOwnerName");
    windows
        .iter()
        .map(|window| {
            let pid = window
                .get(&pid_key)?
                .downcast::<CFNumber>()
                .ok()?
                .as_i64()?;
            // An application without a name has no such entry.
            let name = window
                .get(&name_key)
                .and_then(|name| name.downcast::<CFString>().ok())
                .map(|name| name.to_string())
                .unwrap_or_default();
            Some((u32::try_from(pid).ok()?, name))
        })
        .collect()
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
