//! Shared types and helpers for accepting and answering module calls.

pub(crate) mod bind_facts;
pub(crate) use cerebellum_core::runtime::{clock, error};
pub(crate) use cerebellum_desktop::runtime::result_schema;
pub(crate) mod release {
    #[cfg(test)]
    pub(crate) use cerebellum_desktop::for_tests::release::{
        release_inputs_from_build_bindings, BuildReleaseBindings,
    };
    pub(crate) use cerebellum_desktop::runtime::compiled_release_inputs;
    pub use cerebellum_desktop::runtime::ComputerReleaseInputs;
}
pub(crate) mod replies;
