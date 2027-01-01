//! Agent-data service wiring and the tests that require the module's routes.

pub(crate) use crate::agent_data_wire::{bind_admitted, handle};
pub(crate) use cerebellum_agent_data::agent_data::{error, unavailable};
pub(crate) use cerebellum_agent_data::agent_data::{released, waiting, write_context, Participant};

pub(crate) mod door {
    pub(crate) use cerebellum_agent_data::agent_data::door::{decode_result, Door, REQUEST_LIMIT};
    #[cfg(test)]
    pub(crate) use cerebellum_agent_data::for_tests::{hex, is_lower_hex};
}

#[cfg(any(test, module_fixtures))]
pub(crate) mod test_fixture;
#[cfg(test)]
pub(crate) mod tests;
