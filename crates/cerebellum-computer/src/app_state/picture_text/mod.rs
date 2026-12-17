//! Read-only text recognition from the pixels of a released picture.

mod contract;
mod decode;
mod geometry;
#[cfg(target_os = "macos")]
mod macos;
mod render;

#[cfg(any(test, feature = "test-support"))]
pub use contract::{read_picture_text_with, PictureTextPasses};
pub use contract::{
    OutlinePass, Pass, PictureTextFacts, RawLine, RawLineGeometry, RawQuad, RawRect, TextPass,
};
#[cfg(any(test, feature = "test-support"))]
pub use decode::check_released_jpeg;
pub use decode::{DecodedPicture, PictureTextInput};
pub use geometry::{PictureTextRow, PictureTextRows};
pub use render::{has_picture_text_prefix, render_picture_text_suffix};

#[cfg(target_os = "macos")]
pub fn read_picture_text(
    bgra: &[u8],
    width: u32,
    height: u32,
    keep_going: &dyn Fn() -> bool,
) -> PictureTextFacts {
    contract::read_picture_text_with(&macos::VisionPasses, bgra, width, height, keep_going)
}

/// Without a native reader, leave the picture untouched and report no facts.
#[cfg(not(target_os = "macos"))]
pub fn read_picture_text(
    _bgra: &[u8],
    _width: u32,
    _height: u32,
    _keep_going: &dyn Fn() -> bool,
) -> PictureTextFacts {
    PictureTextFacts {
        text: Pass::Unavailable,
        outlines: OutlinePass::NotRun,
    }
}
