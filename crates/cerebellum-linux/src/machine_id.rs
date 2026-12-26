use std::fs::File;
use std::io::Read;
use std::path::Path;

/// The ID that this installation of Linux gave itself, from systemd or, without
/// systemd, from D-Bus. It isn't part of a home folder, so a copy of one doesn't
/// carry it along. `man machine-id` asks programs not to show or store it as it
/// is: derive something from it instead.
#[cfg(target_os = "linux")]
pub fn machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|path| read(Path::new(path)))
}

fn read(path: &Path) -> Option<String> {
    let mut text = String::new();
    // One byte more than a valid file has, so a longer one is refused below.
    File::open(path)
        .ok()?
        .take(34)
        .read_to_string(&mut text)
        .ok()?;
    let id = text.strip_suffix('\n').unwrap_or(&text);
    // An image that never started says "uninitialized" here or has an empty file.
    let valid = id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && id.bytes().any(|byte| byte != b'0');
    valid.then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_id_is_read() {
        let directory = std::env::temp_dir().join(format!("ck-machine-id-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("machine-id");
        assert_eq!(read(&path), None);
        let id = "0123456789abcdef0123456789abcdef";
        for (text, expected) in [
            (format!("{id}\n"), Some(id)),
            (id.to_owned(), Some(id)),
            (String::new(), None),
            ("uninitialized\n".into(), None),
            (format!("{}\n", "0".repeat(32)), None),
            (format!("{}\n", id.to_uppercase()), None),
            (format!("{id}\n\n"), None),
            (format!("{id}0\n"), None),
            (format!("{}\n", &id[1..]), None),
        ] {
            std::fs::write(&path, &text).unwrap();
            assert_eq!(read(&path).as_deref(), expected, "{text:?}");
        }
        std::fs::write(&path, b"\xff").unwrap();
        assert_eq!(read(&path), None);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
