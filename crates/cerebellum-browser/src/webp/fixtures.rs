use super::split_chunk;
use base64::{engine::general_purpose::STANDARD, Engine as _};

/// Pictures of 24 by 16 pixels, written by libwebp's `cwebp` and `webpmux`.
pub const LOSSY: &str = "UklGRs4AAABXRUJQVlA4IMIAAACQBwCdASoYABAAPjEUiEKiISEYBAAgAwS2K+BAv6oEIA/gH4gRRWh+BvIKYDqAeoD7AMb/6QD//6Q1/gP5z2bf8ABNLQAA/vHTfj9P8Zw69/+xYFVW1I/+j2pSOSo79tC7HS/D2pSOSo/aJDOmwf+xcs0CMXNeUaj+hw9Ul+EQNZ1E/fg8CHsvAfVX/+8IJjP/wBHacedbo3PnenMtguiepxzy6VAnUyhSJZMr+mXyTvLt7CKnqiBNeSyU+jqF5gAAAA==";
pub const LOSSLESS: &str = "UklGRmgAAABXRUJQVlA4TFsAAAAvF8ADALkuRPQ/dhHR/9CwqbUtC3+xIAIRiMDM5OzkbAQjGMB6HOen1LMTZNsc4vUHnASZtM1cxf+3uoqFqH/Z9A0wpN4BDqkr7OQL0KU+AabUM8AllW00/f0bAA==";
#[cfg(test)]
pub(super) const LOSSY_WITH_PROFILE: &str = "UklGRvwAAABXRUJQVlA4WAoAAAAgAAAAFwAADwAASUNDUBMAAABJQ0MtUFJPRklMRS1TVEFORElOAFZQOCDCAAAAkAcAnQEqGAAQAD4xFIhCoiEhGAQAIAMEtivgQL+qBCAP4B+IEUVofgbyCmA6gHqA+wDG/+kA//+kNf4D+c9m3/AATS0AAP7x034/T/GcOvf/sWBVVtSP/o9qUjkqO/bQux0vw9qUjkqP2iQzpsH/sXLNAjFzXlGo/ocPVJfhEDWdRP34PAh7LwH1V//vCCYz/8AR2nHnW6Nz53pzLYLonqcc8ulQJ1MoUiWTK/pl8k7y7ewip6ogTXkslPo6heYAAAA=";
pub(super) const LOSSLESS_WITH_PROFILE: &str = "UklGRpYAAABXRUJQVlA4WAoAAAAgAAAAFwAADwAASUNDUBMAAABJQ0MtUFJPRklMRS1TVEFORElOAFZQOExbAAAALxfAAwC5LkT0P3YR0f/QsKm1LQt/sSACEYjAzOTs5GwEIxjAehznp9SzE2TbHOL1B5wEmbTNXMX/t7qKhah/2fQNMKTeAQ6pK+zkC9ClPgGm1DPAJZVtNP39GwA=";
#[cfg(test)]
pub(super) const TRANSPARENT: &str = "UklGRm4AAABXRUJQVlA4WAoAAAAQAAAAFwAADwAAQUxQSBIAAAAFDzAKERFCLJj4S7c/goj+R8xWUDggNgAAABADAJ0BKhgAEAA+0VSjS6gkoyGwCAEAGglAFYXQABA2AAD+7ZA//iHOILajsU+G1Vk6auAAAA==";
#[cfg(test)]
pub(super) const ANIMATED: &str = "UklGRoIBAABXRUJQVlA4WAoAAAACAAAAFwAADwAAQU5JTQYAAAD/////AABBTk1G2gAAAAAAAAAAABcAAA8AAGQAAABWUDggwgAAAJAHAJ0BKhgAEAA+MRSIQqIhIRgEACADBLYr4EC/qgQgD+AfiBFFaH4G8gpgOoB6gPsAxv/pAP//pDX+A/nPZt/wAE0tAAD+8dN+P0/xnDr3/7FgVVbUj/6PalI5Kjv20LsdL8PalI5Kj9okM6bB/7FyzQIxc15RqP6HD1SX4RA1nUT9+DwIey8B9Vf/7wgmM//AEdpx51ujc+d6cy2C6J6nHPLpUCdTKFIlkyv6ZfJO8u3sIqeqIE15LJT6OoXmAAAAQU5NRnQAAAAAAAAAAAAXAAAPAABkAAAAVlA4TFsAAAAvF8ADALkuRPQ/dhHR/9CwqbUtC3+xIAIRiMDM5OzkbAQjGMB6HOen1LMTZNsc4vUHnASZtM1cxf+3uoqFqH/Z9A0wpN4BDqkr7OQL0KU+AabUM8AllW00/f0bAA==";
#[cfg(test)]
pub(super) const STILL: [&str; 5] = [
    LOSSY,
    LOSSLESS,
    LOSSY_WITH_PROFILE,
    LOSSLESS_WITH_PROFILE,
    TRANSPARENT,
];

pub(super) fn decoded(picture: &str) -> Vec<u8> {
    STANDARD.decode(picture).unwrap()
}

/// Whether the picture in this whole WebP is a lossless one.
pub fn is_lossless(bytes: &[u8]) -> bool {
    let mut rest = &bytes[12..];
    while let Some((name, _, after)) = split_chunk(rest) {
        if name == b"VP8L" {
            return true;
        }
        rest = after;
    }
    false
}

/// The lossless picture with `bytes` of metadata, to make it weigh more.
pub fn heavy(bytes: u32) -> String {
    let extended = chunks(LOSSLESS_WITH_PROFILE);
    let metadata = [b"EXIF", bytes.to_le_bytes().as_slice()].concat();
    let padded = vec![0; (bytes + bytes % 2) as usize];
    STANDARD.encode(file(&[&extended, &metadata, &padded]))
}

/// The lossless picture with a header that claims another size.
pub fn claiming(width: u32, height: u32) -> String {
    let mut bytes = decoded(LOSSLESS);
    let size = (width - 1) | (height - 1) << 14;
    bytes[21..25].copy_from_slice(&size.to_le_bytes());
    STANDARD.encode(bytes)
}

/// `chunks` as a file whose header gives its true length.
pub(super) fn file(chunks: &[&[u8]]) -> Vec<u8> {
    let chunks = chunks.concat();
    let length = u32::try_from(chunks.len() + 4).unwrap().to_le_bytes();
    [b"RIFF", length.as_slice(), b"WEBP", &chunks].concat()
}

/// Everything after the 12 bytes of the file header.
pub(super) fn chunks(picture: &str) -> Vec<u8> {
    decoded(picture)[12..].to_vec()
}
