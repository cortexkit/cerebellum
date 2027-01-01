pub use super::{serving::SourceRead, Availability, StatusSource};
pub mod reader;
pub mod status;
pub mod stores;

pub fn available() -> Availability {
    Availability {
        unavailable_reason: None,
    }
}

pub fn unavailable_reason(status: Availability) -> Option<&'static str> {
    status.unavailable_reason
}

pub mod eds {
    pub use super::super::eds::{
        encode_id, Bus, BusFactory, Client, EdsSource, Kind, Source, ACCEPTED_BUS_NAMES,
    };
}

pub mod outlook {
    pub use super::super::outlook::source::*;
}

pub fn unit(
    plane: &super::AbilityPlane,
    token: super::Token,
) -> Option<&crate::ability_source::SourceUnit> {
    plane.units.for_token(token)
}
