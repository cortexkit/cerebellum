//! System-wide shortcuts, as Windows itself keeps them.

use std::io;
use std::marker::PhantomData;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU16, Ordering};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_SHIFT,
};

/// A virtual key with the modifiers held on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotKey {
    pub key: u16,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

/// A shortcut that belongs to the calling thread until this is dropped. Windows
/// takes it back only on the thread that registered it, so it can't be sent to
/// another one.
pub struct RegisteredHotKey {
    id: i32,
    _thread: PhantomData<*const ()>,
}

impl RegisteredHotKey {
    /// Fails with `ERROR_HOTKEY_ALREADY_REGISTERED` (1409) when any program of
    /// this session, this one included, already has the shortcut.
    pub fn register(hot_key: HotKey) -> io::Result<Self> {
        static NEXT: AtomicU16 = AtomicU16::new(0);
        // A program may use the IDs up to 0xBFFF. Only registrations of one
        // thread share them, and few exist at a time.
        let id = i32::from(NEXT.fetch_add(1, Ordering::Relaxed) % 0xBFFF) + 1;
        let modifiers = [
            (hot_key.control, MOD_CONTROL),
            (hot_key.alt, MOD_ALT),
            (hot_key.shift, MOD_SHIFT),
        ]
        .into_iter()
        .filter(|(held, _)| *held)
        .fold(0, |all, (_, modifier)| all | modifier);
        // SAFETY: Without a window the shortcut belongs to this thread. The
        // call takes no pointers.
        if unsafe { RegisterHotKey(null_mut(), id, modifiers, u32::from(hot_key.key)) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            id,
            _thread: PhantomData,
        })
    }

    /// Give the shortcut back and report whether Windows took it.
    pub fn release(self) -> io::Result<()> {
        let released = self.unregister();
        std::mem::forget(self);
        released
    }

    /// Whether the shortcut was pressed since it was registered. Windows tells
    /// the thread that registered it.
    #[cfg(feature = "desk-probe")]
    pub fn was_pressed(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_REMOVE, WM_HOTKEY};
        // SAFETY: An all-zero `MSG` is valid, and the call only fills it.
        unsafe {
            let mut message = std::mem::zeroed();
            PeekMessageW(&mut message, null_mut(), WM_HOTKEY, WM_HOTKEY, PM_REMOVE) != 0
        }
    }

    fn unregister(&self) -> io::Result<()> {
        // SAFETY: This value can't leave the thread that registered the ID.
        if unsafe { UnregisterHotKey(null_mut(), self.id) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for RegisteredHotKey {
    fn drop(&mut self) {
        let _ = self.unregister();
    }
}

/// Register a shortcut on the calling thread and give it back at once. `Ok`
/// means that no program had it. Windows has no call that only looks.
pub fn try_hot_key(hot_key: HotKey) -> io::Result<()> {
    RegisteredHotKey::register(hot_key)?.release()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{
        ERROR_HOTKEY_ALREADY_REGISTERED, ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION,
    };

    /// A shortcut that no ordinary program uses. Each test has its own, because
    /// the whole session shares them.
    fn rare(key: u16) -> HotKey {
        HotKey {
            key,
            control: true,
            alt: true,
            shift: true,
        }
    }

    /// Windows keeps shortcuts only for a session with a desktop. A build
    /// machine that runs its jobs as a service has none, and every registration
    /// there fails with this one error.
    fn without_a_desktop(key: u16) -> bool {
        let refused = try_hot_key(rare(key)).err().and_then(|e| e.raw_os_error());
        let missing = refused == Some(ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION as i32);
        if missing {
            eprintln!("not checked: no interactive window station here");
        }
        missing
    }

    #[test]
    fn windows_hot_key_reading_leaves_the_shortcut_free() {
        const VK_F22: u16 = 0x85;
        if without_a_desktop(VK_F22) {
            return;
        }
        for _ in 0..3 {
            try_hot_key(rare(VK_F22)).unwrap();
        }
    }

    #[test]
    fn windows_hot_key_reading_finds_a_shortcut_that_another_thread_registered() {
        const VK_F23: u16 = 0x86;
        if without_a_desktop(VK_F23) {
            return;
        }
        let (registered, wait) = std::sync::mpsc::channel();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let held = RegisteredHotKey::register(rare(VK_F23)).unwrap();
            registered.send(()).unwrap();
            let _ = ended.recv();
            held.release().unwrap();
        });
        wait.recv().unwrap();
        assert_eq!(
            try_hot_key(rare(VK_F23)).unwrap_err().raw_os_error(),
            Some(ERROR_HOTKEY_ALREADY_REGISTERED as i32)
        );
        // Other modifiers make another shortcut.
        let fewer = HotKey {
            shift: false,
            ..rare(VK_F23)
        };
        try_hot_key(fewer).unwrap();
        drop(end);
        holder.join().unwrap();
        try_hot_key(rare(VK_F23)).unwrap();
    }
}
