//! Read the image's own version resource from its locked bytes, not an
//! adjacent language DLL or a second open of the image path.

use std::io::{Read, Seek, SeekFrom};

type ReadResult<T> = Result<T, ()>;

fn word(bytes: &[u8], offset: usize) -> ReadResult<usize> {
    Ok(u16::from_le_bytes(span(bytes, offset, 2)?.try_into().map_err(|_| ())?) as usize)
}

fn dword(bytes: &[u8], offset: usize) -> ReadResult<usize> {
    Ok(u32::from_le_bytes(span(bytes, offset, 4)?.try_into().map_err(|_| ())?) as usize)
}

fn span(bytes: &[u8], offset: usize, length: usize) -> ReadResult<&[u8]> {
    bytes
        .get(offset..offset.checked_add(length).ok_or(())?)
        .ok_or(())
}

#[derive(Clone)]
pub(super) struct VersionFacts {
    pub has_certificate_table: bool,
    pub original_filename: Option<String>,
    pub description: Option<String>,
}

struct Section {
    virtual_address: usize,
    offset: usize,
    length: usize,
}

fn checked_range(len: usize, offset: usize, size: usize) -> ReadResult<()> {
    (offset.checked_add(size).ok_or(())? <= len)
        .then_some(())
        .ok_or(())
}

fn read_at(
    reader: &mut (impl Read + Seek),
    len: usize,
    offset: usize,
    size: usize,
) -> ReadResult<Vec<u8>> {
    checked_range(len, offset, size)?;
    let mut bytes = vec![0; size];
    reader
        .seek(SeekFrom::Start(offset as u64))
        .map_err(|_| ())?;
    reader.read_exact(&mut bytes).map_err(|_| ())?;
    Ok(bytes)
}

pub(super) fn read_image_version(
    reader: &mut (impl Read + Seek),
    len: usize,
) -> ReadResult<VersionFacts> {
    let dos = read_at(reader, len, 0, 64)?;
    if !dos.starts_with(b"MZ") {
        return Err(());
    }
    let pe = dword(&dos, 60)?;
    let header = read_at(reader, len, pe, 24)?;
    let coff = header.strip_prefix(b"PE\0\0").ok_or(())?;
    let optional_size = word(coff, 16)?;
    let optional_offset = pe.checked_add(24).ok_or(())?;
    let optional = &read_at(reader, len, optional_offset, optional_size)?;
    let dir = match word(optional, 0)? {
        0x10b => 96,
        0x20b => 112,
        _ => return Err(()),
    };
    let directories = dword(optional, dir - 4)?;
    let data_directory = |index: usize| {
        if directories <= index {
            return Ok((0, 0));
        }
        let offset = dir + index * 8;
        Ok((dword(optional, offset)?, dword(optional, offset + 4)?))
    };
    let (cert_offset, cert_length) = data_directory(4)?;
    let has_certificate_table = cert_offset != 0 || cert_length != 0;
    let size_of_headers = dword(optional, 60)?;
    checked_range(len, 0, size_of_headers)?;
    if has_certificate_table {
        // The certificate table is excluded from Authenticode hashing; no
        // part of the headers or mapped resource sections may overlap it.
        if cert_length == 0 || cert_offset < size_of_headers || cert_offset % 8 != 0 {
            return Err(());
        }
        checked_range(len, cert_offset, cert_length)?;
    }
    let section_offset = optional_offset.checked_add(optional_size).ok_or(())?;
    let section_table = read_at(reader, len, section_offset, 40 * word(coff, 2)?)?;
    let mut sections = Vec::<Section>::new();
    for entry in section_table.as_chunks::<40>().0 {
        let virtual_address = dword(entry, 12)?;
        let length = dword(entry, 16)?;
        let offset = dword(entry, 20)?;
        if length != 0 {
            checked_range(len, offset, length)?;
            if offset < size_of_headers || (has_certificate_table && offset + length > cert_offset)
            {
                return Err(());
            }
            sections.push(Section {
                virtual_address,
                offset,
                length,
            });
        }
    }
    sections.sort_unstable_by_key(|section| section.offset);
    if sections
        .windows(2)
        .any(|pair| pair[0].offset + pair[0].length > pair[1].offset)
    {
        return Err(());
    }
    let translate = |address: usize, length: usize| -> ReadResult<usize> {
        let mut candidates = sections.iter().filter_map(|section| {
            let relative = address.checked_sub(section.virtual_address)?;
            (relative.checked_add(length)? <= section.length).then(|| section.offset + relative)
        });
        let offset = candidates.next().ok_or(())?;
        if candidates.next().is_some() {
            return Err(());
        }
        checked_range(len, offset, length)?;
        Ok(offset)
    };
    let (resource, resource_length) = data_directory(2)?;
    let mut facts = VersionFacts {
        has_certificate_table,
        original_filename: None,
        description: None,
    };
    if resource == 0 && resource_length == 0 {
        return Ok(facts);
    }
    let directory = translate(resource, resource_length)?;
    let read_directory = |offset: usize, size: usize| {
        checked_range(resource_length, offset, size)?;
        Ok(directory + offset)
    };
    if let Some(values) = versions(reader, len, read_directory, translate)? {
        facts.original_filename = unanimous(&values, |v| v.0.as_deref());
        facts.description = unanimous(&values, |v| v.1.as_deref());
    }
    Ok(facts)
}

type Strings = (Option<String>, Option<String>);

fn unanimous(values: &[Strings], get: impl Fn(&Strings) -> Option<&str>) -> Option<String> {
    let name = get(values.first()?)?;
    values
        .iter()
        .all(|other| get(other) == Some(name))
        .then(|| name.to_owned())
}

fn entries(
    reader: &mut (impl Read + Seek),
    len: usize,
    directory: &impl Fn(usize, usize) -> ReadResult<usize>,
    offset: usize,
    remaining: &mut usize,
) -> ReadResult<Vec<u8>> {
    let header = read_at(reader, len, directory(offset, 16)?, 16)?;
    let count = word(&header, 12)? + word(&header, 14)?;
    // Count directories as well as entries, including empty or repeated directories.
    *remaining = remaining.checked_sub(count + 1).ok_or(())?;
    read_at(reader, len, directory(offset + 16, count * 8)?, count * 8)
}

fn versions(
    reader: &mut (impl Read + Seek),
    len: usize,
    directory: impl Fn(usize, usize) -> ReadResult<usize>,
    translate: impl Fn(usize, usize) -> ReadResult<usize>,
) -> ReadResult<Option<Vec<Strings>>> {
    let mut remaining = 16_384;
    let mut values = Vec::new();
    let mut valid = true;
    let mut leaves = 0;
    for kind in entries(reader, len, &directory, 0, &mut remaining)?
        .as_chunks::<8>()
        .0
    {
        if dword(kind, 0)? != 16 {
            continue;
        }
        let names = subdirectory(kind)?;
        for name in entries(reader, len, &directory, names, &mut remaining)?
            .as_chunks::<8>()
            .0
        {
            let languages = entries(reader, len, &directory, subdirectory(name)?, &mut remaining)?;
            for language in languages.as_chunks::<8>().0 {
                let leaf = read_at(reader, len, directory(dword(language, 4)?, 16)?, 16)?;
                let size = dword(&leaf, 4)?;
                let offset = translate(dword(&leaf, 0)?, size)?;
                // The version block has a 16-bit length. Allow alignment padding,
                // but never read an arbitrarily large resource as version data.
                leaves += 1;
                if size > 65_536 || leaves > 256 {
                    return Err(());
                }
                let version = read_at(reader, len, offset, size)?;
                // Malformed version strings provide no program name. Continue
                // checking pointers so an invalid string cannot mask a bad span.
                if valid && (version_strings(&version, &mut values).is_err() || values.len() > 256)
                {
                    valid = false;
                }
            }
        }
    }
    Ok(valid.then_some(values))
}

fn subdirectory(entry: &[u8]) -> ReadResult<usize> {
    let target = dword(entry, 4)?;
    (target & 0x8000_0000 != 0)
        .then_some(target & 0x7fff_ffff)
        .ok_or(())
}

fn utf16(bytes: &[u8]) -> ReadResult<String> {
    let (units, tail) = bytes.as_chunks::<2>();
    if !tail.is_empty() {
        return Err(());
    }
    let data: Vec<_> = units.iter().copied().map(u16::from_le_bytes).collect();
    if data.contains(&0) {
        return Err(());
    }
    String::from_utf16(&data).map_err(|_| ())
}

fn aligned(offset: usize) -> usize {
    (offset + 3) & !3
}

struct Block<'a> {
    key: String,
    value: &'a [u8],
    children: &'a [u8],
}

fn block(bytes: &[u8]) -> ReadResult<(Block<'_>, &[u8])> {
    let length = word(bytes, 0)?;
    let bytes_in_block = span(bytes, 0, length)?;
    let kind = word(bytes_in_block, 4)?;
    let value_size = word(bytes_in_block, 2)? * if kind == 1 { 2 } else { 1 };
    let key_bytes = bytes_in_block.get(6..).ok_or(())?;
    let key_len = 2 * key_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .position(|pair| *pair == [0, 0])
        .ok_or(())?;
    let key = utf16(span(key_bytes, 0, key_len)?)?;
    let value_offset = aligned(6 + key_len + 2).min(length);
    let value = span(bytes_in_block, value_offset, value_size)?;
    let children = &bytes_in_block[aligned(value_offset + value_size).min(length)..];
    Ok((
        Block {
            key,
            value,
            children,
        },
        &bytes[aligned(length).min(bytes.len())..],
    ))
}

fn children(mut bytes: &[u8], mut each: impl FnMut(Block<'_>) -> ReadResult<()>) -> ReadResult<()> {
    while bytes.len() >= 6 {
        let (child, rest) = block(bytes)?;
        each(child)?;
        bytes = rest;
    }
    Ok(())
}

fn version_strings(bytes: &[u8], values: &mut Vec<Strings>) -> ReadResult<()> {
    let (root, _) = block(bytes)?;
    if root.key != "VS_VERSION_INFO" {
        return Err(());
    }
    let start = values.len();
    children(root.children, |group| {
        if group.key != "StringFileInfo" {
            return Ok(());
        }
        children(group.children, |table| {
            let (mut original, mut description) = (None, None);
            children(table.children, |entry| {
                let slot = match entry.key.as_str() {
                    "OriginalFilename" => &mut original,
                    "FileDescription" => &mut description,
                    _ => return Ok(()),
                };
                let value = utf16(entry.value.strip_suffix(&[0, 0]).ok_or(())?)?;
                if slot.replace(value).is_some() {
                    return Err(());
                }
                Ok(())
            })?;
            values.push((
                original.filter(|value| !value.trim().is_empty()),
                description.filter(|value| !value.trim().is_empty()),
            ));
            if values.len() > 256 {
                return Err(());
            }
            Ok(())
        })
    })?;
    if values.len() == start {
        values.push((None, None));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_version(bytes: &[u8]) -> ReadResult<VersionFacts> {
        read_image_version(&mut std::io::Cursor::new(bytes), bytes.len())
    }

    fn set16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn set32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn make_block(name: &str, text: &str, children: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; 6];
        for ch in name.encode_utf16().chain([0]) {
            bytes.extend(ch.to_le_bytes());
        }
        bytes.resize(aligned(bytes.len()), 0);
        set16(&mut bytes, 4, 1);
        if !text.is_empty() {
            set16(&mut bytes, 2, (text.encode_utf16().count() + 1) as u16);
            for ch in text.encode_utf16().chain([0]) {
                bytes.extend(ch.to_le_bytes());
            }
        }
        for child in children {
            bytes.resize(aligned(bytes.len()), 0);
            bytes.extend(child);
        }
        let size = bytes.len() as u16;
        set16(&mut bytes, 0, size);
        bytes
    }

    fn version_image(originals: &[&str]) -> Vec<u8> {
        let tables: Vec<_> = originals
            .iter()
            .enumerate()
            .map(|(i, name)| {
                make_block(
                    &format!("{i:08X}"),
                    "",
                    &[
                        make_block("OriginalFilename", name, &[]),
                        make_block("FileDescription", "Fixture", &[]),
                    ],
                )
            })
            .collect();
        let version = make_block(
            "VS_VERSION_INFO",
            "",
            &[make_block("StringFileInfo", "", &tables)],
        );
        let mut bytes = vec![0; 2048];
        bytes[..2].copy_from_slice(b"MZ");
        set32(&mut bytes, 60, 64);
        bytes[64..68].copy_from_slice(b"PE\0\0");
        set16(&mut bytes, 70, 1);
        set16(&mut bytes, 84, 224);
        let opt = 88;
        set16(&mut bytes, opt, 0x10b);
        set32(&mut bytes, opt + 60, 512);
        set32(&mut bytes, opt + 92, 16);
        set32(&mut bytes, opt + 112, 4096);
        set32(&mut bytes, opt + 116, 1536);
        let section = opt + 224;
        set32(&mut bytes, section + 12, 4096);
        set32(&mut bytes, section + 16, 1536);
        set32(&mut bytes, section + 20, 512);
        let resource = &mut bytes[512..];
        set16(resource, 14, 1);
        set32(resource, 16, 16);
        set32(resource, 20, 0x8000_0018);
        set16(resource, 38, 1);
        set32(resource, 40, 1);
        set32(resource, 44, 0x8000_0030);
        set16(resource, 62, 1);
        set32(resource, 64, 0x409);
        set32(resource, 68, 72);
        set32(resource, 72, 4096 + 88);
        set32(resource, 76, version.len() as u32);
        resource[88..88 + version.len()].copy_from_slice(&version);
        bytes
    }

    /// The protected list and the script hosts are matched by the names that
    /// Windows' own programs state, so read them from the real files.
    #[cfg(windows)]
    #[test]
    fn windows_programs_state_the_original_names_that_are_matched() {
        use crate::platform::windows_principal::{
            shell_image, signed_script_host, Principal, SYSTEM_SCRIPT_HOSTS,
        };

        let system = cerebellum_windows::windows_system_directory().unwrap();
        let original = |name: &str| {
            let powershell = system.join(r"WindowsPowerShell\v1.0").join(name);
            let mut file = [system.join(name), powershell]
                .iter()
                .find_map(|path| std::fs::File::open(path).ok())?;
            let len = file.metadata().unwrap().len() as usize;
            read_image_version(&mut file, len)
                .unwrap()
                .original_filename
        };
        let mut found = 0;
        for name in SYSTEM_SCRIPT_HOSTS {
            let Some(program) = original(name) else {
                continue;
            };
            found += 1;
            let principal = Principal::Signed {
                root: [0; 32],
                cn: "Microsoft Windows".into(),
                organization: "Microsoft Corporation".into(),
                program,
            };
            assert!(signed_script_host(&principal), "{name}: {principal}");
        }
        assert!(
            found >= 5,
            "only {found} of Windows' script hosts were read"
        );
        if let Some(prompt) = original("CredentialUIBroker.exe") {
            assert!(shell_image(&prompt), "{prompt}");
        }
    }

    #[test]
    fn original_filename_comes_from_the_images_version_tables() {
        let found = image_version(&version_image(&["Fixture.exe", "Fixture.exe"])).unwrap();
        assert!(!found.has_certificate_table);
        assert_eq!(found.original_filename.as_deref(), Some("Fixture.exe"));
        assert_eq!(found.description.as_deref(), Some("Fixture"));
        assert_eq!(
            image_version(&version_image(&["Fixture.exe", "Other.exe"]))
                .unwrap()
                .original_filename,
            None
        );
        assert_eq!(
            image_version(&version_image(&[]))
                .unwrap()
                .original_filename,
            None
        );
    }

    #[test]
    fn windows_stream_image_refuses_a_version_leaf_outside_the_file() {
        let mut bytes = version_image(&["Fixture.exe"]);
        set32(&mut bytes, 512 + 72, 8192);
        assert!(image_version(&bytes).is_err());
    }

    #[test]
    fn a_certificate_table_cannot_supply_unsigned_version_bytes() {
        let mut bytes = version_image(&["Fixture.exe"]);
        set32(&mut bytes, 88 + 96 + 32, 600);
        set32(&mut bytes, 88 + 96 + 36, 512);
        assert!(image_version(&bytes).is_err());
    }
}
