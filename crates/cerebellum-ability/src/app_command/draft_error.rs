use std::fmt;

/// A refusal containing only a fixed field pointer and reason, never input text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftError {
    pub field: String,
    pub reason: DraftReason,
}

impl fmt::Display for DraftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "draft argument at {:?}: {}",
            self.field,
            self.reason.as_str()
        )
    }
}

impl std::error::Error for DraftError {}

/// The closed set of reasons returned by the draft decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DraftReason {
    TooLarge,
    NotJson,
    DuplicateMember,
    MemberUnknown,
    MemberMissing,
    WrongType,
    CountOutOfRange,
    AddressInvalid,
    FromInvalid,
    NotUnique,
    LengthOutOfRange,
    TextControl,
    Blank,
}

impl DraftReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::NotJson => "not_json",
            Self::DuplicateMember => "duplicate_member",
            Self::MemberUnknown => "member_unknown",
            Self::MemberMissing => "member_missing",
            Self::WrongType => "wrong_type",
            Self::CountOutOfRange => "count_out_of_range",
            Self::AddressInvalid => "address_invalid",
            Self::FromInvalid => "from_invalid",
            Self::NotUnique => "not_unique",
            Self::LengthOutOfRange => "length_out_of_range",
            Self::TextControl => "text_control",
            Self::Blank => "blank",
        }
    }
}
