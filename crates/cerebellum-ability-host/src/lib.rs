//! Loads WebAssembly abilities under the host's sandbox rules.

mod load;
#[cfg(test)]
mod load_tests;

pub use load::{LoadError, Module};
