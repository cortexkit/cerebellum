//! Check isolation using metadata, without reading the runner's store records.

use std::{
    collections::BTreeMap,
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

type Entries = BTreeMap<PathBuf, (u32, u64, u64)>;

pub(super) struct AmbientDataHome {
    namespace: PathBuf,
    before: Entries,
}

impl AmbientDataHome {
    pub(super) fn capture() -> Self {
        let namespace = cerebellum_core::platform_dirs::data_home()
            .expect("the Windows runner has an absolute data home")
            .join("cortexkit/cerebellum");
        let before = snapshot(&namespace).expect("read ambient data-home metadata");
        Self { namespace, before }
    }
}

impl Drop for AmbientDataHome {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let after =
                snapshot(&self.namespace).expect("read ambient data-home metadata after fixture");
            assert!(
                after == self.before,
                "the fixture changed the real Cerebellum data home: {:?}",
                self.namespace
            );
        }
    }
}

fn snapshot(root: &Path) -> io::Result<Entries> {
    fn walk(
        root: &Path,
        path: &Path,
        metadata: &fs::Metadata,
        entries: &mut Entries,
    ) -> io::Result<()> {
        let attributes = metadata.file_attributes();
        entries.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            (attributes, metadata.file_size(), metadata.last_write_time()),
        );
        // Never read file bytes or traverse a reparse point in the ambient store.
        if metadata.is_dir() && attributes & 0x400 == 0 {
            for child in fs::read_dir(path)? {
                let child = child?.path();
                walk(root, &child, &fs::symlink_metadata(&child)?, entries)?;
            }
        }
        Ok(())
    }

    let mut entries = Entries::new();
    match fs::symlink_metadata(root) {
        Ok(metadata) => walk(root, root, &metadata, &mut entries)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(entries)
}
