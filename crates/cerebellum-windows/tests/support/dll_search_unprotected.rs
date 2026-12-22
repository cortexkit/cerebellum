//! The DLL search fixture, linked with the default options as the control.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[path = "dll_search_program.rs"]
mod program;

fn main() {
    program::main();
}
