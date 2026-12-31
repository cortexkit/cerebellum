//! Reads the size of a still WebP picture from its headers.
//!
//! Nothing here decodes pixels. The check makes sure that the file is whole and
//! holds exactly one picture that can't move, because a reader that meets an
//! animated WebP decodes it in full size. The layout is RFC 9649's.

/// The size of the one still picture in `bytes`, or `None` for anything else.
pub(crate) fn still_picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let (header, mut rest) = bytes.split_first_chunk::<12>()?;
    let length = usize::try_from(little_endian(&header[4..8])).ok()?;
    if &header[..4] != b"RIFF" || length != bytes.len() - 8 || &header[8..] != b"WEBP" {
        return None;
    }
    let mut canvas = None;
    let mut picture = None;
    let mut last_place = 0;
    while !rest.is_empty() {
        let (name, data, after) = split_chunk(rest)?;
        rest = after;
        // The order the format gives its chunks. Requiring each place to be
        // later than the last one also refuses a second picture.
        let place = match name {
            b"VP8X" => 1,
            b"ICCP" => 2,
            b"ALPH" => 3,
            b"VP8 " | b"VP8L" => 4,
            b"EXIF" => 5,
            b"XMP " => 6,
            _ => return None,
        };
        // Without a VP8X header the picture is the file's only chunk.
        let lone_picture = place == 4 && last_place == 0;
        if place <= last_place || (canvas.is_none() && place != 1 && !lone_picture) {
            return None;
        }
        match name {
            b"VP8X" => canvas = Some(canvas_size(data)?),
            b"VP8 " => picture = Some(lossy_size(data)?),
            // A lossless picture holds its own transparency, never beside it.
            b"VP8L" if last_place != 3 => picture = Some(lossless_size(data)?),
            b"VP8L" => return None,
            _ => {}
        }
        last_place = place;
    }
    picture.filter(|size| canvas.is_none_or(|canvas| canvas == *size))
}

/// Splits off the first chunk: its name, its data, and what follows the zero
/// byte that pads data of an odd length.
fn split_chunk(bytes: &[u8]) -> Option<(&[u8; 4], &[u8], &[u8])> {
    let (name, rest) = bytes.split_first_chunk::<4>()?;
    let (length, rest) = rest.split_first_chunk::<4>()?;
    let length = usize::try_from(little_endian(length)).ok()?;
    let (data, rest) = rest.split_at_checked(length)?;
    let rest = if length % 2 == 1 {
        rest.strip_prefix(&[0])?
    } else {
        rest
    };
    Some((name, data, rest))
}

/// The canvas size a `VP8X` header declares, unless the file may be animated.
fn canvas_size(data: &[u8]) -> Option<(u32, u32)> {
    const ANIMATION: u8 = 0b10;
    let data: &[u8; 10] = data.try_into().ok()?;
    (data[0] & ANIMATION == 0).then(|| {
        (
            little_endian(&data[4..7]) + 1,
            little_endian(&data[7..10]) + 1,
        )
    })
}

/// The size in the first bytes of a lossy picture, which must be a key frame.
fn lossy_size(data: &[u8]) -> Option<(u32, u32)> {
    let header = data.first_chunk::<10>()?;
    let tag = little_endian(&header[..3]);
    let key_frame = tag & 1 == 0;
    let known_version = (tag >> 1) & 7 <= 3;
    let shown = (tag >> 4) & 1 == 1;
    let first_partition_fits = ((tag >> 5) as usize) < data.len();
    if !key_frame
        || !known_version
        || !shown
        || !first_partition_fits
        || header[3..6] != [0x9d, 0x01, 0x2a]
    {
        return None;
    }
    // The two bits above each length only ask a player to stretch the picture.
    let width = little_endian(&header[6..8]) & 0x3fff;
    let height = little_endian(&header[8..10]) & 0x3fff;
    (width != 0 && height != 0).then_some((width, height))
}

/// The size in the first bytes of a lossless picture.
fn lossless_size(data: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: u8 = 0x2f;
    let header = data.first_chunk::<5>()?;
    let bits = little_endian(&header[1..]);
    let version = bits >> 29;
    (header[0] == SIGNATURE && version == 0)
        .then(|| ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
}

/// The value of up to four bytes, the lowest first.
fn little_endian(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .rev()
        .fold(0, |value, byte| (value << 8) | u32::from(*byte))
}

#[cfg(any(test, browser_fixtures))]
pub(crate) mod fixtures;

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn a_still_picture_gives_its_size() {
        for picture in STILL {
            assert_eq!(still_picture_size(&decoded(picture)), Some((24, 16)));
        }
        for bytes in [0, 1, 1000] {
            let heavy = decoded(&heavy(bytes));
            assert!(heavy.len() > bytes as usize);
            assert_eq!(still_picture_size(&heavy), Some((24, 16)));
        }
        for (width, height) in [(2000, 1000), (1, 1), (16384, 16384)] {
            let picture = decoded(&claiming(width, height));
            assert_eq!(still_picture_size(&picture), Some((width, height)));
        }
        assert!(is_lossless(&decoded(LOSSLESS_WITH_PROFILE)));
        assert!(!is_lossless(&decoded(LOSSY_WITH_PROFILE)));
    }

    #[test]
    fn a_picture_cut_anywhere_is_refused() {
        for picture in STILL {
            let whole = decoded(picture);
            for length in 0..whole.len() {
                assert_eq!(still_picture_size(&whole[..length]), None, "{length}");
                // A header that agrees with the cut length must not help.
                if length > 12 {
                    assert_eq!(still_picture_size(&file(&[&whole[12..length]])), None);
                }
            }
        }
    }

    #[test]
    fn a_wrong_length_or_bytes_after_the_picture_are_refused() {
        for picture in STILL {
            for change in [-2i64, -1, 1, 2] {
                let mut wrong = decoded(picture);
                let length = i64::try_from(wrong.len()).unwrap() - 8 + change;
                wrong[4..8].copy_from_slice(&u32::try_from(length).unwrap().to_le_bytes());
                assert_eq!(still_picture_size(&wrong), None, "{change}");
            }
            let mut longer = decoded(picture);
            longer.extend(b"more");
            assert_eq!(still_picture_size(&longer), None);
        }
        // The chunk itself claims more than the file holds.
        let mut wrong = decoded(LOSSLESS);
        wrong[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(still_picture_size(&wrong), None);
        // Data of an odd length needs its padding byte, and it is zero.
        let mut wrong = decoded(LOSSLESS);
        *wrong.last_mut().unwrap() = 1;
        assert_eq!(still_picture_size(&wrong), None);
        wrong.pop();
        assert_eq!(still_picture_size(&file(&[&wrong[12..]])), None);
    }

    #[test]
    fn a_picture_that_may_move_or_a_second_picture_is_refused() {
        assert_eq!(still_picture_size(&decoded(ANIMATED)), None);
        // The flag alone is enough, whatever follows it.
        let mut flagged = decoded(LOSSY_WITH_PROFILE);
        flagged[20] |= 0b10;
        assert_eq!(still_picture_size(&flagged), None);
        let (lossy, lossless) = (chunks(LOSSY), chunks(LOSSLESS));
        for two in [[&lossy, &lossy], [&lossy, &lossless], [&lossless, &lossy]] {
            assert_eq!(still_picture_size(&file(&[two[0], two[1]])), None);
        }
        for picture in [LOSSY_WITH_PROFILE, LOSSLESS_WITH_PROFILE] {
            assert_eq!(
                still_picture_size(&file(&[&chunks(picture), &lossless])),
                None
            );
        }
    }

    #[test]
    fn chunks_out_of_place_or_unknown_are_refused() {
        let (lossy, lossless) = (chunks(LOSSY), chunks(LOSSLESS));
        // 18 bytes of VP8X, then what the header announces.
        let extended = &chunks(LOSSY_WITH_PROFILE)[..18];
        let alpha = &chunks(TRANSPARENT)[18..44];
        assert_eq!(&alpha[..4], b"ALPH");
        assert_eq!(
            still_picture_size(&file(&[extended, alpha, &lossy])),
            Some((24, 16))
        );
        let exif = b"EXIF\x02\0\0\0ab";
        assert_eq!(
            still_picture_size(&file(&[extended, &lossy, exif])),
            Some((24, 16))
        );
        for wrong in [
            file(&[]),
            file(&[extended]),
            file(&[extended, extended, &lossy]),
            file(&[extended, &lossy, alpha]),
            file(&[extended, alpha, &lossless]),
            file(&[extended, b"WHAT\0\0\0\0", &lossy]),
            file(&[exif, &lossy]),
            file(&[&lossy, exif]),
            file(&[&lossy, extended]),
        ] {
            assert_eq!(still_picture_size(&wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_picture_header_that_is_not_a_whole_still_frame_is_refused() {
        let changed = |picture: &str, at: usize, value: u8| {
            let mut bytes = decoded(picture);
            assert_ne!(bytes[at], value);
            bytes[at] = value;
            still_picture_size(&bytes)
        };
        // Bytes 20 and up are the picture's own header.
        let tag = decoded(LOSSY)[20];
        assert_eq!(changed(LOSSY, 20, tag | 1), None, "not a key frame");
        assert_eq!(changed(LOSSY, 20, tag & !0x10), None, "not shown");
        assert_eq!(changed(LOSSY, 20, tag | 0x0e), None, "unknown version");
        assert_eq!(changed(LOSSY, 22, 0xff), None, "first partition too long");
        assert_eq!(changed(LOSSY, 23, 0x9c), None, "start code");
        assert_eq!(changed(LOSSY, 26, 0), None, "no width");
        assert_eq!(changed(LOSSLESS, 20, 0x2e), None, "signature");
        assert_eq!(changed(LOSSLESS, 24, 0x20), None, "version");
        assert_eq!(changed(LOSSLESS, 0, b'r'), None, "file name");
        assert_eq!(changed(LOSSLESS, 8, b'w'), None, "file type");
        // The canvas must be as large as the picture. Bytes 24 to 29 hold it.
        for at in 24..30 {
            assert_eq!(changed(LOSSY_WITH_PROFILE, at, 1), None, "{at}");
            assert_eq!(changed(LOSSLESS_WITH_PROFILE, at, 1), None, "{at}");
        }
    }

    #[test]
    fn no_changed_byte_makes_the_check_panic() {
        for picture in STILL.into_iter().chain([ANIMATED]) {
            let whole = decoded(picture);
            for at in 0..whole.len() {
                for value in [0, 1, 0x7f, 0x80, 0xff] {
                    let mut changed = whole.clone();
                    changed[at] = value;
                    let _ = still_picture_size(&changed);
                }
            }
        }
    }
}
