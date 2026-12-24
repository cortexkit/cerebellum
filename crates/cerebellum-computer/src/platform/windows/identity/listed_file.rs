//! Whether a program file is still the one that a list of installed apps was
//! read from.
//!
//! The person approves a program from that list, and the launch looks at the
//! file again before and after Windows creates its process. Windows itself can
//! change the file's metadata in between: when it starts a program for the
//! first time after an update, it notes its signature check in an extended
//! attribute of the file (`$KERNEL.PURGE.ESBCACHE`), and that moves the file's
//! change time.
//!
//! The change time is there to catch a write whose write time was set back.
//! Equal bytes, read while nobody can write to the file, answer that question
//! directly, so a moved change time alone doesn't refuse a launch.
//!
//! This settles what is on the disk. Windows keeps a program's image in memory
//! as long as something uses it, and starts the same file from that image, also
//! when its bytes were changed and put back through a handle that stayed open.
//! That takes an account which may write to the program while the person may
//! not. It could as well replace the program for the next time that the person
//! opens it, so a launch from here gives it nothing new.

/// What a file system says about a file without reading its contents.
pub(in crate::platform::windows) trait Stamp: Copy + Eq {
    /// Whether nothing but the change time differs from `listed`.
    fn differs_only_in_change_time(&self, listed: &Self) -> bool;
}

pub(in crate::platform::windows) type Sha256 = [u8; 32];

/// The outcome of one look at a file that is still the listed one.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::platform::windows) struct Listed<F> {
    pub facts: F,
    pub change_time_moved: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::platform::windows) enum NotListed<E> {
    /// It is another file, or it has another size, write time or number of
    /// names than the listed one.
    OtherStamp,
    /// The stamp moved while the file was read.
    MovedMeanwhile,
    /// The metadata would pass, but the contents are not the listed ones.
    OtherBytes,
    Unread(E),
}

/// Look once at the file that the caller holds against writes and deletes.
///
/// `read` must read everything through that held file, without anything it
/// remembers: the bytes and their hash, the signature with its catalog, and
/// who may write to the file and its folders. `listed_sha256` is the hash from
/// the list. Without it, the look only confirms the list itself, and the
/// change time has to be equal as well.
pub(in crate::platform::windows) fn look<S: Stamp, F, E>(
    listed: &S,
    listed_sha256: Option<&Sha256>,
    mut stamp: impl FnMut() -> Result<S, E>,
    read: impl FnOnce() -> Result<(F, Sha256), E>,
) -> Result<Listed<F>, NotListed<E>> {
    let now = stamp().map_err(NotListed::Unread)?;
    let change_time_moved = now != *listed;
    if change_time_moved && (listed_sha256.is_none() || !now.differs_only_in_change_time(listed)) {
        return Err(NotListed::OtherStamp);
    }
    let (facts, sha256) = read().map_err(NotListed::Unread)?;
    if stamp().map_err(NotListed::Unread)? != now {
        return Err(NotListed::MovedMeanwhile);
    }
    if listed_sha256.is_some_and(|listed| *listed != sha256) {
        return Err(NotListed::OtherBytes);
    }
    Ok(Listed {
        facts,
        change_time_moved,
    })
}

/// Look again, once, if the file moved during the look. Windows can write its
/// attribute at any moment after the program was started, but it writes it only
/// once. The second look reads everything anew.
pub(in crate::platform::windows) fn look_again_if_moved<T, E>(
    mut look: impl FnMut() -> Result<T, E>,
    moved: impl FnOnce(&E) -> bool,
) -> Result<T, E> {
    match look() {
        Err(error) if moved(&error) => look(),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Pretend {
        id: u8,
        size: u64,
        written: u64,
        changed: u64,
        names: u32,
    }

    impl Stamp for Pretend {
        fn differs_only_in_change_time(&self, listed: &Self) -> bool {
            Self {
                changed: listed.changed,
                ..*self
            } == *listed
        }
    }

    const LISTED: Pretend = Pretend {
        id: 1,
        size: 217_088,
        written: 100,
        changed: 200,
        names: 2,
    };
    const NOTED: Pretend = Pretend {
        changed: 300,
        ..LISTED
    };
    const BYTES: Sha256 = [7; 32];
    const OTHER_BYTES: Sha256 = [8; 32];

    /// One look at a file whose stamp reads as `stamps`, in this order.
    fn once(
        stamps: [Pretend; 2],
        listed_sha256: Option<&Sha256>,
        read: Result<Sha256, &'static str>,
    ) -> Result<Listed<&'static str>, NotListed<&'static str>> {
        let mut stamps = stamps.into_iter();
        look(
            &LISTED,
            listed_sha256,
            || Ok(stamps.next().expect("one stamp before and one after")),
            || read.map(|sha256| ("signed", sha256)),
        )
    }

    fn passed(change_time_moved: bool) -> Result<Listed<&'static str>, NotListed<&'static str>> {
        Ok(Listed {
            facts: "signed",
            change_time_moved,
        })
    }

    #[test]
    fn an_unchanged_file_with_its_listed_bytes_passes() {
        assert_eq!(once([LISTED; 2], Some(&BYTES), Ok(BYTES)), passed(false));
        assert_eq!(once([LISTED; 2], None, Ok(BYTES)), passed(false));
    }

    #[test]
    fn a_moved_change_time_passes_with_equal_bytes_and_is_reported() {
        assert_eq!(once([NOTED; 2], Some(&BYTES), Ok(BYTES)), passed(true));
        // The listed change time stays the reference, so a later look with the
        // same moved change time needs the equal bytes again.
        assert_eq!(
            once([NOTED; 2], Some(&BYTES), Ok(OTHER_BYTES)),
            Err(NotListed::OtherBytes)
        );
    }

    #[test]
    fn other_bytes_are_refused_even_with_every_time_set_back() {
        for stamp in [LISTED, NOTED] {
            assert_eq!(
                once([stamp; 2], Some(&BYTES), Ok(OTHER_BYTES)),
                Err(NotListed::OtherBytes)
            );
        }
    }

    #[test]
    fn equal_bytes_never_excuse_another_file_size_write_time_or_name() {
        for other in [
            Pretend { id: 2, ..NOTED },
            Pretend { size: 1, ..NOTED },
            Pretend {
                written: 101,
                ..NOTED
            },
            // A new hard link moves the change time as well.
            Pretend { names: 3, ..NOTED },
        ] {
            let result = look(
                &LISTED,
                Some(&BYTES),
                || Ok::<_, &str>(other),
                || -> Result<((), Sha256), _> { panic!("the stamp already refuses this file") },
            );
            assert_eq!(result, Err(NotListed::OtherStamp), "{other:?}");
        }
    }

    #[test]
    fn a_look_that_confirms_the_list_itself_keeps_the_change_time() {
        assert_eq!(
            once([NOTED; 2], None, Ok(BYTES)),
            Err(NotListed::OtherStamp)
        );
    }

    #[test]
    fn a_refused_signature_or_folder_stays_refused_with_equal_bytes() {
        assert_eq!(
            once([NOTED; 2], Some(&BYTES), Err("the folder is writable")),
            Err(NotListed::Unread("the folder is writable"))
        );
    }

    #[test]
    fn an_attribute_written_during_a_look_needs_one_whole_look_more() {
        let mut looks = [[LISTED, NOTED], [NOTED, NOTED]].into_iter();
        let mut reads = 0;
        let mut twice = |sha256| {
            look_again_if_moved(
                || {
                    reads += 1;
                    once(looks.next().unwrap(), Some(&BYTES), Ok(sha256))
                },
                |error| *error == NotListed::MovedMeanwhile,
            )
        };
        assert_eq!(twice(BYTES), passed(true));
        assert_eq!(reads, 2, "the second look reads everything anew");

        // A file that keeps moving is refused.
        let mut changed = LISTED.changed;
        let moving = look_again_if_moved(
            || {
                changed += 1;
                let now = Pretend { changed, ..LISTED };
                let after = Pretend {
                    changed: changed + 1,
                    ..LISTED
                };
                once([now, after], Some(&BYTES), Ok(BYTES))
            },
            |error| *error == NotListed::MovedMeanwhile,
        );
        assert_eq!(moving, Err(NotListed::MovedMeanwhile));

        // Any other refusal ends the launch at the first look.
        let mut looks = 0;
        let refused = look_again_if_moved(
            || {
                looks += 1;
                once([NOTED; 2], Some(&BYTES), Ok(OTHER_BYTES))
            },
            |error| *error == NotListed::MovedMeanwhile,
        );
        assert_eq!((refused, looks), (Err(NotListed::OtherBytes), 1));
    }
}
