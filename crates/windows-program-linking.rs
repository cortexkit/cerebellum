//! Linker options for the Windows programs this repository releases, shared by
//! the build scripts that apply them.
//!
//! Anyone can copy a program into a folder of their own and put a DLL with a
//! system DLL's name, or a `<program>.exe.manifest` file, beside the copy. The
//! copy still passes every check of the program file, so nothing planted beside
//! it may take effect.
//!
//! These options do not protect against a program that redirects `C:` for its
//! own logon session, which an ordinary account can do. Windows finds System32
//! through `C:`, so a planted DLL might then load; nobody has measured that.
//! Such a program is part of an accepted limit: a program of the same account
//! can write into our process.
//!
//! The options come from build scripts, not a repository Cargo config, because
//! release builds refuse such a config. `scripts/release/check-windows-crt.py`
//! refuses a release package whose programs lack either property.

const MSVC_PROGRAM_LINK_ARGS: &[&str] = &[
    // LOAD_LIBRARY_SEARCH_SYSTEM32: Windows resolves the import table from
    // System32 only, before any code in the program runs. DLLs loaded later by
    // name are limited by `cerebellum_windows::search_dlls_in_system32_only`.
    "/DEPENDENTLOADFLAG:0x800",
    // The flag above does not reach the DLLs that System32's own DLLs load
    // while the program starts. Windows looks for those in the program's folder
    // first: d3d11.dll brings in dxgi.dll that way, and crypt32.dll and
    // wintrust.dll bring in msasn1.dll. Delay loading waits for the first call
    // into the DLL, after `main` has limited the search to System32. The list
    // is every DLL the programs import that is not on Windows' KnownDLLs list,
    // because what each one loads varies between Windows versions.
    // bcryptprimitives.dll is left out: it loads nothing else and the Rust
    // runtime uses it. DELAY_LOAD_ONLY in the release check repeats the list.
    "/DELAYLOAD:bcrypt.dll",
    "/DELAYLOAD:credui.dll",
    "/DELAYLOAD:crypt32.dll",
    "/DELAYLOAD:d3d11.dll",
    "/DELAYLOAD:dwmapi.dll",
    "/DELAYLOAD:wintrust.dll",
    "/DELAYLOAD:wtsapi32.dll",
    "delayimp.lib",
    // Not a mistake when a program uses only some of these DLLs.
    "/IGNORE:4199",
    // Windows ignores a manifest file beside a program that embeds its own. Ours
    // comes from `cortexkit_windows_program_info::embed`, together with the name
    // and the icon: a program has one directory of resources, so a manifest that
    // the linker embeds beside that one is never found. It asks for `asInvoker`
    // and nothing else, so DPI awareness, long paths and the code page stay as
    // they are without one.
    "/MANIFEST:NO",
];

/// The options for the target being built. Empty unless Microsoft's linker (or
/// one that accepts its options) links the target; GNU builds are only linted.
pub fn program_link_args() -> &'static [&'static str] {
    let windows = std::env::var_os("CARGO_CFG_WINDOWS").is_some();
    if windows && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        MSVC_PROGRAM_LINK_ARGS
    } else {
        &[]
    }
}
