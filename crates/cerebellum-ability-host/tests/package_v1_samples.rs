use std::{
    fs,
    path::{Path, PathBuf},
};

use cerebellum_ability_host::Module;

fn subdirs(path: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.path())
}

fn only_subdir(path: &Path) -> PathBuf {
    let mut dirs = subdirs(path);
    let dir = dirs
        .next()
        .unwrap_or_else(|| panic!("no directory in {}", path.display()));
    assert!(
        dirs.next().is_none(),
        "multiple directories in {}",
        path.display()
    );
    dir
}

#[test]
fn loads_every_valid_package_v1_sample() {
    let vectors = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cerebellum-ability/tests/vectors/package-v1");
    let mut loaded = 0;
    // The package vectors use `valid-` for accepted samples and other names for refusals.
    for sample in subdirs(&vectors).filter(|dir| {
        dir.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("valid-"))
    }) {
        let module = only_subdir(&only_subdir(&sample)).join("module.wasm");
        let bytes =
            fs::read(&module).unwrap_or_else(|err| panic!("read {}: {err}", module.display()));
        Module::load(&bytes).unwrap_or_else(|err| panic!("load {}: {err}", module.display()));
        loaded += 1;
    }
    assert!(loaded > 0, "no valid samples in {}", vectors.display());
}
