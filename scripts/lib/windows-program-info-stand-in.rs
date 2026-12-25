//! Stands in for the crate `cortexkit-windows-program-info` where a script builds
//! `crates/cerebellum/build.rs` outside the workspace. Off Windows the real crate
//! does nothing, too, and this one needn't be in Cargo's cache.

pub struct Program<'a> {
    pub file: &'a str,
    pub description: &'a str,
    pub version: &'a str,
}

pub fn embed(program: &Program<'_>) {
    let _ = (program.file, program.description, program.version);
}

pub fn module_name(id: &str) -> &str {
    id
}
