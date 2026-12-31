use super::{
    DurableState, FilesystemJournalStorage, InMemoryJournalStorage, JournalStorage, StorageError,
};
use crate::format_floor::DurableFormat;

/// Where a plane's audit journal is written.
///
/// Stated at every construction site rather than defaulted. Wiring the journal
/// with a durable default silently pointed the wire tests at the OPERATOR'S
/// audit data -- a gate run left three real records in a directory enrolled for
/// fleet backup, and every test passed. A default that is right for production
/// and wrong for tests fails in the direction nobody inspects.
///
/// Live probes use `Isolated` too, unless they first require a scratch data
/// home so a durability probe cannot mix its records with the operator's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalPersistence {
    /// The operator's journal under the data home.
    Durable,
    /// Held in memory and discarded with the plane. For tests.
    Isolated,
}

impl JournalPersistence {
    pub fn for_module(real_module: bool) -> Self {
        if real_module {
            Self::Durable
        } else {
            Self::Isolated
        }
    }

    pub fn is_durable(&self) -> bool {
        *self == Self::Durable
    }
}

/// Where a journal that honours [`JournalPersistence`] keeps its state.
///
/// One storage type for both choices, so a plane's journal has the same type
/// whichever the caller picked. The alternative, a type per choice, would have
/// to be threaded through every plane that holds a journal, and a plane whose
/// type only admits the filesystem is how an isolated plane kept writing to the
/// operator's data home.
#[derive(Clone, Debug)]
pub enum PlaneJournalStorage {
    /// The operator's journal file under the data home.
    Filesystem(FilesystemJournalStorage),
    /// A journal that starts empty and is discarded with the plane.
    InMemory(InMemoryJournalStorage),
}

impl JournalStorage for PlaneJournalStorage {
    fn load(&self) -> Result<DurableState, StorageError> {
        match self {
            Self::Filesystem(storage) => storage.load(),
            Self::InMemory(storage) => storage.load(),
        }
    }

    fn save(&self, state: &DurableState) -> Result<(), StorageError> {
        match self {
            Self::Filesystem(storage) => storage.save(state),
            Self::InMemory(storage) => storage.save(state),
        }
    }

    fn raise_format(&self, format: DurableFormat) -> Result<(), StorageError> {
        match self {
            Self::Filesystem(storage) => storage.raise_format(format),
            Self::InMemory(storage) => storage.raise_format(format),
        }
    }
}
