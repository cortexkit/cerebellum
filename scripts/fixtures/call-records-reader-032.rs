//! Compiled by the 0.3.2 checkout, never linked to the current reader.

use cerebellum::journal::call_records::{
    Begin, CallRecordError, CallRecords, FilesystemCallRecordStorage,
};
use std::{fs, path::PathBuf};

fn main() {
    let mut args = std::env::args_os().skip(1);
    let phase = args.next().expect("phase");
    let home = PathBuf::from(args.next().expect("scratch home"));
    assert_eq!(
        fs::read(home.join("this-is-a-test")).unwrap(),
        b"local-call-records-undo"
    );
    let path = home.join("cortexkit/cerebellum/journal/call_records.jsonl");
    let calls = CallRecords::open(Box::new(FilesystemCallRecordStorage::new(path)), 10);
    let result = calls.begin("direct", "historical-key", "c", 20);
    if matches!(result, Begin::Execute(_)) {
        use std::{fs::OpenOptions, io::Write as _};
        writeln!(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(home.join("effects"))
                .unwrap(),
            "effect"
        )
        .unwrap();
    }
    if phase == "seed" {
        assert!(matches!(result, Begin::Execute(_)));
    } else {
        assert_eq!(phase, "refuse");
        assert!(matches!(
            result,
            Begin::Unavailable(CallRecordError::UnknownVersion(7))
        ));
    }
    println!("observed {phase:?}: {result:?}");
}
