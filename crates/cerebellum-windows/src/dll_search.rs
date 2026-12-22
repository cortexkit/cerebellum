//! Keep DLLs that load at run time from coming out of the program's folder.
//!
//! The linker flag in `crates/windows-program-linking.rs` covers the DLLs in
//! the program's import table. Everything here is about the ones loaded later,
//! including the imports that the same file makes the linker delay.

use std::io;
use windows::core::{IInspectable, Result, RuntimeName, HSTRING};
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

/// For the rest of this process, find a DLL that is loaded by bare name in
/// System32 only: not in the program's folder, the current folder or `PATH`.
/// Call it before anything else in `main`.
///
/// This covers loads that name no search flags of their own, including those
/// inside Windows and the Rust standard library, whose panic backtraces load
/// `dbghelp.dll` by name. A load by full path is unaffected. COM, Windows
/// Runtime and graphics driver components registered outside System32 load
/// that way, so they still start. A call that passes its own search flags is
/// also unaffected; `require_registered_class` covers the one such case.
pub fn search_dlls_in_system32_only() -> io::Result<()> {
    // SAFETY: the call takes one documented flag and no pointers.
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Return an error when Windows has no registration for the runtime class `C`.
///
/// Call it before the `windows` crate first uses the class. When Windows does
/// not know a class, the crate guesses DLL names from the class name (for
/// `Windows.Graphics.Capture.GraphicsCaptureItem`, `Windows.Graphics.Capture.dll`
/// and shorter names) and loads them with flags that put the program's folder
/// first, which `search_dlls_in_system32_only` cannot change.
///
/// The calling thread must already be in a COM apartment.
pub(crate) fn require_registered_class<C: RuntimeName>() -> Result<()> {
    // SAFETY: the class name outlives the call, and the returned reference is
    // owned and released here.
    unsafe { RoGetActivationFactory::<IInspectable>(&HSTRING::from(C::NAME)) }.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Management::Deployment::PackageManager;
    use windows::Win32::Foundation::REGDB_E_CLASSNOTREG;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    struct UnknownClass;

    impl RuntimeName for UnknownClass {
        const NAME: &'static str = "CortexKit.Tests.UnknownClass";
    }

    #[test]
    fn only_a_registered_runtime_class_passes() {
        // SAFETY: this test thread keeps its apartment until it ends.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        require_registered_class::<PackageManager>().unwrap();
        let error = require_registered_class::<UnknownClass>().unwrap_err();
        assert_eq!(error.code(), REGDB_E_CLASSNOTREG);
    }
}
