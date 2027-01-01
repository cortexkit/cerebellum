pub(crate) use super::{serving::SourceRead, Availability, StatusSource};
pub(crate) mod reader;
pub(crate) mod status;
pub(crate) mod stores;

pub(crate) fn available() -> Availability {
    Availability {
        unavailable_reason: None,
    }
}

pub(crate) fn unavailable_reason(status: Availability) -> Option<&'static str> {
    status.unavailable_reason
}

pub(crate) mod eds {
    pub(crate) use super::super::eds::{
        encode_id, Bus, BusFactory, Client, EdsSource, Kind, Source, ACCEPTED_BUS_NAMES,
    };
}

pub(crate) mod outlook {
    pub(crate) use super::super::outlook::source::*;
}

pub(crate) fn unit(
    plane: &super::AbilityPlane,
    token: super::Token,
) -> Option<&crate::ability_source::SourceUnit> {
    plane.units.for_token(token)
}
