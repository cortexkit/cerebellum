//! The DLL search fixture, linked by build.rs like the released programs.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[path = "dll_search_program.rs"]
mod program;

fn main() {
    program::main();
}
