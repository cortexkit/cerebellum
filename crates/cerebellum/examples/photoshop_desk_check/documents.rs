//! The test documents, and what a picture of each must show.
//!
//! Every document that the check writes itself has the same four fields: red in
//! the upper left, light or transparent in the upper right, green in the lower
//! left and blue in the lower right.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

/// How a document that the check writes stores its picture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Rgb,
    /// One layer, whose upper right field is transparent.
    Transparent,
    SixteenBit,
    Cmyk,
    Multichannel,
}

pub struct Written {
    /// Two documents have the same name, so each has a folder of its own.
    pub folder: &'static str,
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub format: Format,
}

const fn written(
    folder: &'static str,
    name: &'static str,
    (width, height): (u32, u32),
    format: Format,
) -> Written {
    Written {
        folder,
        name,
        width,
        height,
        format,
    }
}

/// The name of two documents, one wide and one high.
pub const SAME_NAME: &str = "desk-same.psd";
/// The document that the steps about failures try to export.
pub const TRANSPARENT: &str = "desk-transparent.psd";

pub const WRITTEN: &[Written] = &[
    written("one", TRANSPARENT, (640, 400), Format::Transparent),
    written("one", "desk-16-bit.psd", (640, 400), Format::SixteenBit),
    written("one", "desk-cmyk.psd", (640, 400), Format::Cmyk),
    // Wider than 8,192 pixels, which save for web is known to have trouble with.
    written("one", "desk-wide.psd", (9_000, 40), Format::Rgb),
    // Save for web may not take this mode.
    written("one", MULTICHANNEL, (640, 400), Format::Multichannel),
    written("one", SAME_NAME, (640, 400), Format::Rgb),
    written("two", SAME_NAME, (400, 640), Format::Rgb),
];

pub const MULTICHANNEL: &str = "desk-multichannel.psd";

/// Photoshop makes these, and they are never saved.
pub const UNSAVED: &str = "desk-unsaved";
pub const ARTBOARDS: &str = "desk-artboards";
pub const SLICES: &str = "desk-slices";

/// Write all documents into new folders below `folder`.
pub fn write_all(folder: &Path) -> io::Result<()> {
    let mut new = fs::DirBuilder::new();
    new.mode(0o700);
    new.create(folder)?;
    new.create(folder.join("one"))?;
    new.create(folder.join("two"))?;
    for document in WRITTEN {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(folder.join(document.folder).join(document.name))?
            .write_all(&photoshop_file(document))?;
    }
    Ok(())
}

/// The names of the documents whose file no longer has the bytes that
/// `write_all` wrote.
pub fn changed_files(folder: &Path) -> Vec<&'static str> {
    WRITTEN
        .iter()
        .filter(|document| {
            fs::read(folder.join(document.folder).join(document.name)).ok()
                != Some(photoshop_file(document))
        })
        .map(|document| document.name)
        .collect()
}

/// Red, green, blue and opacity of each field, in reading order.
const FIELDS: [[u8; 4]; 4] = [
    [220, 30, 30, 255],
    [240, 240, 240, 255],
    [30, 150, 30, 255],
    [30, 30, 200, 255],
];

fn field(document: &Written, index: usize) -> [u8; 4] {
    if document.format == Format::Transparent && index == 1 {
        [0; 4]
    } else {
        FIELDS[index]
    }
}

/// One channel after the other, as a Photoshop file stores a picture.
fn channel(document: &Written, value: impl Fn([u8; 4]) -> u8) -> Vec<u8> {
    let wide = document.format == Format::SixteenBit;
    let mut bytes = Vec::new();
    for y in 0..document.height {
        for x in 0..document.width {
            let index =
                usize::from(x >= document.width / 2) + 2 * usize::from(y >= document.height / 2);
            let value = value(field(document, index));
            bytes.extend(std::iter::repeat_n(value, if wide { 2 } else { 1 }));
        }
    }
    bytes
}

/// A file in Adobe's documented Photoshop format, without compression.
fn photoshop_file(document: &Written) -> Vec<u8> {
    let color = |index: usize| channel(document, move |pixel| pixel[index]);
    let opacity = || channel(document, |pixel| pixel[3]);
    let (mode, channels): (u16, Vec<_>) = match document.format {
        Format::Rgb | Format::SixteenBit => (3, (0..3).map(color).collect()),
        Format::Transparent => (3, (0..3).map(color).chain([opacity()]).collect()),
        // Both store ink, and 255 is none. The three colours of light are the
        // opposites of these three inks, so the values stay the same.
        Format::Cmyk => (4, (0..3).map(color).chain([opacity()]).collect()),
        Format::Multichannel => (7, (0..3).map(color).collect()),
    };
    let depth: u16 = if document.format == Format::SixteenBit {
        16
    } else {
        8
    };

    let mut file = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
    file.extend((channels.len() as u16).to_be_bytes());
    file.extend(document.height.to_be_bytes());
    file.extend(document.width.to_be_bytes());
    file.extend(depth.to_be_bytes());
    file.extend(mode.to_be_bytes());
    // No colour table and no extra data.
    file.extend([0; 8]);
    let layers = if document.format == Format::Transparent {
        one_layer(document, &channels)
    } else {
        Vec::new()
    };
    file.extend((layers.len() as u32).to_be_bytes());
    file.extend(layers);
    // The whole picture, not compressed.
    file.extend([0; 2]);
    file.extend(channels.concat());
    file
}

fn one_layer(document: &Written, channels: &[Vec<u8>]) -> Vec<u8> {
    // The minus says that the last channel of the whole picture is opacity.
    let mut info = (-1_i16).to_be_bytes().to_vec();
    info.extend([0; 8]);
    info.extend(document.height.to_be_bytes());
    info.extend(document.width.to_be_bytes());
    info.extend((channels.len() as u16).to_be_bytes());
    for (id, channel) in [0_i16, 1, 2, -1].iter().zip(channels) {
        info.extend(id.to_be_bytes());
        info.extend((channel.len() as u32 + 2).to_be_bytes());
    }
    info.extend(b"8BIMnorm");
    // Full opacity, no clipping, visible.
    info.extend([255, 0, 0, 0]);
    // No mask, no blending ranges, and a name padded to four bytes.
    let name = b"\x06fields\0";
    info.extend((8 + name.len() as u32).to_be_bytes());
    info.extend([0; 8]);
    info.extend(name);
    for channel in channels {
        info.extend([0; 2]);
        info.extend(channel);
    }
    info.resize(info.len().next_multiple_of(4), 0);

    let mut section = (info.len() as u32).to_be_bytes().to_vec();
    section.extend(info);
    // No mask that covers all layers.
    section.extend([0; 4]);
    section
}

/// The one of red, green and blue that is much stronger than the others.
fn strongest([red, green, blue, opacity]: [u8; 4]) -> Option<usize> {
    let others = [green.max(blue), red.max(blue), red.max(green)];
    [red, green, blue]
        .iter()
        .zip(others)
        .position(|(own, other)| opacity == 255 && *own > other.saturating_add(50))
}

/// What an exported PNG shows.
pub struct Shown {
    pub width: u32,
    pub height: u32,
    pub has_profile: bool,
    /// The colour in the middle of each field, as in [`FIELDS`].
    middles: [[u8; 4]; 4],
}

impl Shown {
    pub fn read(png: &Path) -> Result<Self, String> {
        let failed = |error: png::DecodingError| format!("not a readable PNG: {error}");
        let file = fs::File::open(png).map_err(|error| error.to_string())?;
        let mut decoder = png::Decoder::new(file);
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().map_err(failed)?;
        let has_profile = reader.info().icc_profile.is_some() || reader.info().srgb.is_some();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let frame = reader.next_frame(&mut pixels).map_err(failed)?;
        let samples = frame.color_type.samples();
        let middle = |right: bool, low: bool| {
            let place = |length: u32, far: bool| length as usize * if far { 3 } else { 1 } / 4;
            let at =
                place(frame.height, low) * frame.line_size + place(frame.width, right) * samples;
            match pixels[at..at + samples] {
                [gray] => [gray, gray, gray, 255],
                [gray, opacity] => [gray, gray, gray, opacity],
                [red, green, blue] => [red, green, blue, 255],
                [red, green, blue, opacity] => [red, green, blue, opacity],
                _ => [0; 4],
            }
        };
        Ok(Self {
            width: frame.width,
            height: frame.height,
            has_profile,
            middles: [
                middle(false, false),
                middle(true, false),
                middle(false, true),
                middle(true, true),
            ],
        })
    }

    /// Which colour is the strongest in the upper left: 0 for red, 1 for green,
    /// 2 for blue.
    pub fn first_colour(&self) -> Option<usize> {
        strongest(self.middles[0])
    }

    /// Photoshop may convert the colours to another colour space. Check each
    /// patch separately so a low contrast colour is distinguishable from a resize.
    pub fn difference(&self, document: &Written) -> String {
        let [red, light, green, blue] = self.middles;
        let light_is_right = if document.format == Format::Transparent {
            light[3] == 0
        } else {
            light.iter().all(|value| *value > 200)
        };
        let mut problems = Vec::new();
        if (self.width, self.height) != (document.width, document.height) {
            problems.push(format!(
                "{} by {} instead of {} by {}",
                self.width, self.height, document.width, document.height
            ));
        }
        if !light_is_right {
            problems.push(format!("upper right: {light:?}"));
        }
        for (index, (name, sample)) in [("red", red), ("green", green), ("blue", blue)]
            .into_iter()
            .enumerate()
        {
            if strongest(sample) != Some(index) {
                problems.push(format!("{name} patch: {sample:?}"));
            }
        }
        problems.join("; ")
    }

    pub fn is_of(&self, document: &Written) -> bool {
        self.difference(document).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cortexkit_test_support::ScratchDir;

    fn u32_at(file: &[u8], at: usize) -> usize {
        u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize
    }

    #[test]
    fn every_document_file_has_a_whole_picture_after_its_header() {
        for document in WRITTEN {
            let file = photoshop_file(document);
            let channels = usize::from(file[13]);
            let sample = usize::from(file[23]) / 8;
            assert_eq!(u32_at(&file, 14), document.height as usize);
            assert_eq!(u32_at(&file, 18), document.width as usize);
            assert_eq!([u32_at(&file, 26), u32_at(&file, 30)], [0, 0]);
            let picture = 38 + u32_at(&file, 34);
            let size = (document.width * document.height) as usize * channels * sample;
            assert_eq!(file.len(), picture + 2 + size, "{}", document.name);
            assert_eq!(picture > 38, document.format == Format::Transparent);
        }
    }

    #[test]
    fn a_changed_document_file_is_noticed() {
        let scratch = ScratchDir::new("photoshop-desk-documents");
        let folder = scratch.join("documents");
        write_all(&folder).unwrap();
        assert!(changed_files(&folder).is_empty());
        fs::write(folder.join("two").join(SAME_NAME), "saved again").unwrap();
        assert_eq!(changed_files(&folder), [SAME_NAME]);
    }

    fn picture_of(document: &Written, folder: &Path) -> Shown {
        let path = folder.join("picture.png");
        let file = fs::File::create(&path).unwrap();
        let mut encoder = png::Encoder::new(file, document.width, document.height);
        encoder.set_color(png::ColorType::Rgba);
        let channels = [0, 1, 2, 3].map(|index| channel(document, move |pixel| pixel[index]));
        let pixels: Vec<u8> = (0..channels[0].len())
            .flat_map(|at| channels.each_ref().map(|channel| channel[at]))
            .collect();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        Shown::read(&path).unwrap()
    }

    #[test]
    fn a_picture_belongs_to_its_document_and_to_no_other_shape_or_opacity() {
        let scratch = ScratchDir::new("photoshop-desk-pictures");
        let find = |folder, name| {
            WRITTEN
                .iter()
                .find(|document| (document.folder, document.name) == (folder, name))
                .unwrap()
        };
        let (wide, high) = (find("one", SAME_NAME), find("two", SAME_NAME));
        let transparent = find("one", TRANSPARENT);
        for document in [wide, high, transparent] {
            let shown = picture_of(document, scratch.path());
            for other in [wide, high, transparent] {
                assert_eq!(shown.is_of(other), std::ptr::eq(document, other));
            }
        }
        // The same size with two fields swapped.
        let mut shown = picture_of(wide, scratch.path());
        assert_eq!(shown.first_colour(), Some(0));
        shown.middles.swap(0, 3);
        assert!(!shown.is_of(wide));
    }

    #[test]
    fn the_cmyk_conversion_missed_the_green_margin_not_the_size_or_opacity() {
        let document = WRITTEN.iter().find(|d| d.format == Format::Cmyk).unwrap();
        let shown = Shown {
            width: 640,
            height: 400,
            has_profile: false,
            middles: [
                [213, 70, 54, 255],
                [237, 233, 232, 255],
                [42, 124, 82, 255],
                [71, 67, 133, 255],
            ],
        };
        assert_eq!(
            shown.difference(document),
            "green patch: [42, 124, 82, 255]"
        );
    }
}
