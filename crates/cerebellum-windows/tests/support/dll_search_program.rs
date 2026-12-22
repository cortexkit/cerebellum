//! Reports which DLLs Windows loaded into this process and which manifest is
//! in effect. `tests/dll_search.rs` runs it beside planted copies, once linked
//! like the released programs and once with the default options.

#[cfg(not(windows))]
pub fn main() {
    panic!("the DLL search fixture only runs on Windows");
}

#[cfg(windows)]
pub fn main() {
    let has = |wanted: &str| std::env::args().skip(1).any(|arg| arg == wanted);
    if has("restrict") {
        cerebellum_windows::search_dlls_in_system32_only().unwrap();
    }
    if has("load-dbghelp") {
        probe::load_dbghelp();
    }
    if has("components") {
        probe::start_components();
    }
    probe::report();
}

#[cfg(windows)]
mod probe {
    use std::ptr::null_mut;
    use windows::core::{IInspectable, HRESULT, HSTRING};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
    };
    use windows::Win32::System::WinRT::{
        RoGetActivationFactory, RoInitialize, RO_INIT_MULTITHREADED,
    };
    use windows_sys::core::{w, GUID};
    use windows_sys::Win32::Globalization::GetACP;
    use windows_sys::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, LoadLibraryW};
    use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // Windows never searches the program's folder for the DLLs on its KnownDLLs
    // list. This puts version.dll, which is not on it, in the import table.
    #[link(name = "version.dll", kind = "raw-dylib", modifiers = "+verbatim")]
    extern "system" {
        fn GetFileVersionInfoSizeW(file: *const u16, ignored: *mut u32) -> u32;
    }

    // These two and the calls below give this program the imports of
    // ck-cerebellum that are not on that list, so that the test also covers the
    // DLLs which those load.
    #[link(name = "credui.dll", kind = "raw-dylib", modifiers = "+verbatim")]
    extern "system" {
        fn CredUIConfirmCredentialsW(target: *const u16, confirm: i32) -> u32;
    }

    #[link(
        name = "bcryptprimitives.dll",
        kind = "raw-dylib",
        modifiers = "+verbatim"
    )]
    extern "system" {
        fn ProcessPrng(buffer: *mut u8, length: usize) -> i32;
    }

    /// Make one harmless call into each delay-loaded DLL except d3d11.dll,
    /// which `start_components` uses.
    fn call_delayed_imports() {
        use windows_sys::Win32::Graphics::Dwm::DwmIsCompositionEnabled;
        use windows_sys::Win32::Security::Cryptography::{
            BCryptCloseAlgorithmProvider, CertCloseStore,
        };
        use windows_sys::Win32::Security::WinTrust::{WinVerifyTrust, WINTRUST_DATA};
        use windows_sys::Win32::System::RemoteDesktop::WTSFreeMemory;
        let mut byte = 0;
        let mut enabled = 0;
        let mut no_action = GUID::from_u128(0);
        // SAFETY: all fields are integers, null pointers or unions of them.
        let mut trust: WINTRUST_DATA = unsafe { std::mem::zeroed() };
        trust.cbStruct = size_of::<WINTRUST_DATA>() as u32;
        // SAFETY: the out-pointers are writable, null is an accepted handle or
        // pointer for each closing call, and no signature provider has the
        // all-zero action identifier, so the trust data is never followed.
        unsafe {
            assert_ne!(ProcessPrng(&mut byte, 1), 0);
            DwmIsCompositionEnabled(&mut enabled);
            BCryptCloseAlgorithmProvider(null_mut(), 0);
            CertCloseStore(null_mut(), 0);
            WTSFreeMemory(null_mut());
            CredUIConfirmCredentialsW(w!("ckdev-dll-search"), 0);
            assert_ne!(
                WinVerifyTrust(null_mut(), &mut no_action, (&raw mut trust).cast()),
                0
            );
        }
    }

    pub fn load_dbghelp() {
        // SAFETY: the name is a terminated static string.
        assert!(!unsafe { LoadLibraryW(w!("dbghelp.dll")) }.is_null());
    }

    /// Start the component kinds the released programs use and print each result.
    pub fn start_components() {
        call_delayed_imports();
        const IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
        // SAFETY: the process keeps this apartment until it ends.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        for (name, class) in [
            ("ui-automation", 0xff48dba4_60ef_4201_aa87_54103eef594e),
            ("imaging", 0xcacaf262_9370_4615_a13b_9f5539da4c0a),
            ("shell-link", 0x00021401_0000_0000_c000_000000000046),
        ] {
            let mut object = null_mut();
            // SAFETY: the identifiers and the out-pointer are valid for the
            // call. The object is deliberately left alive until the process ends.
            let result = unsafe {
                CoCreateInstance(
                    &GUID::from_u128(class),
                    null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IUNKNOWN,
                    &mut object,
                )
            };
            component(name, HRESULT(result));
        }
        for class in [
            "Windows.Graphics.Capture.GraphicsCaptureItem",
            "Windows.Management.Deployment.PackageManager",
        ] {
            // SAFETY: the class name outlives the call.
            let factory = unsafe { RoGetActivationFactory::<IInspectable>(&HSTRING::from(class)) };
            component(class, code(factory));
        }
        component("d3d11-software", d3d11(D3D_DRIVER_TYPE_WARP));
        component("d3d11-hardware", d3d11(D3D_DRIVER_TYPE_HARDWARE));
    }

    fn d3d11(driver: D3D_DRIVER_TYPE) -> HRESULT {
        let mut device = None;
        // SAFETY: the out-pointer is writable, and no adapter or software
        // module is passed.
        code(unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        })
    }

    fn code<T>(result: windows::core::Result<T>) -> HRESULT {
        result.err().map_or(HRESULT(0), |error| error.code())
    }

    fn component(name: &str, result: HRESULT) {
        println!("component={name} {:#010x}", result.0);
    }

    pub fn report() {
        // The call keeps version.dll in the import table; it finds no file.
        // SAFETY: the name is a terminated static string and the second
        // argument may be null.
        assert_eq!(unsafe { GetFileVersionInfoSizeW(w!(""), null_mut()) }, 0);
        // SAFETY: the call takes no arguments.
        println!("code-page={}", unsafe { GetACP() });
        let mut modules = [null_mut(); 1024];
        let mut needed = 0;
        // SAFETY: the pseudo-handle names this process, and the size matches
        // the writable array.
        let read = unsafe {
            EnumProcessModules(
                GetCurrentProcess(),
                modules.as_mut_ptr(),
                size_of_val(&modules) as u32,
                &mut needed,
            )
        };
        assert_ne!(read, 0);
        let count = needed as usize / size_of_val(&modules[0]);
        for module in &modules[..count] {
            let mut path = [0u16; 1024];
            // SAFETY: the module stays loaded, and the size matches the
            // writable buffer.
            let length =
                unsafe { GetModuleFileNameW(*module, path.as_mut_ptr(), path.len() as u32) };
            assert!(length > 0 && (length as usize) < path.len());
            println!(
                "module={}",
                String::from_utf16(&path[..length as usize]).unwrap()
            );
        }
    }
}
