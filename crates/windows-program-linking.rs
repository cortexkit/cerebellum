//! Linker options for the Windows programs this repository releases, shared by
//! the build scripts that apply them.
//!
//! Anyone can copy a program into a folder of their own and put a DLL with a
//! system DLL's name, or a `<program>.exe.manifest` file, beside the copy. The
//! copy still passes every check of the program file, so nothing planted beside
//! it may take effect.
//!
//! The options come from build scripts, not a repository Cargo config, because
//! release builds refuse such a config. `scripts/release/check-windows-crt.py`
//! refuses a release package whose programs lack either property.

const MSVC_PROGRAM_LINK_ARGS: &[&str] = &[
    // LOAD_LIBRARY_SEARCH_SYSTEM32: Windows resolves the import table from
    // System32 only, before any code in the program runs. DLLs loaded later by
    // name are limited by `cerebellum_windows::search_dlls_in_system32_only`.
    "/DEPENDENTLOADFLAG:0x800",
    // Windows ignores a manifest file beside a program that embeds its own.
    // The linker's default manifest asks for `asInvoker` and nothing else, so
    // DPI awareness, long paths and the code page stay as they are without one.
    "/MANIFEST:EMBED",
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
