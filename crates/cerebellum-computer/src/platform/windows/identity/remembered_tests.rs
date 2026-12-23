use super::super::bounded::{Worker, WorkerError};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Failure {
    Deadline,
    Unreadable,
}

/// The hash of a program costs one step per block. Each other reading is
/// counted.
const BLOCKS: usize = 4;

type Table = ImageTable<u8, u32, &'static str, usize>;

/// A running program on a machine that counts what is read.
struct Program {
    pid: u32,
    started: u64,
    mapped_file: u8,
    stamp: u32,
    change_number: Option<i64>,
    bytes: &'static str,
    writable: bool,
    signature: Result<(), Failure>,
    logon: Result<(), Failure>,
    /// How many blocks may still be hashed before the deadline.
    time: usize,
    blocks: usize,
    signatures: usize,
    folders: usize,
    rechecks: usize,
    now: Instant,
}

impl Program {
    fn new(pid: u32) -> Self {
        Self {
            pid,
            started: 77,
            mapped_file: 5,
            stamp: 9,
            change_number: Some(1234),
            bytes: "first",
            writable: true,
            signature: Ok(()),
            logon: Ok(()),
            time: usize::MAX,
            blocks: 0,
            signatures: 0,
            folders: 0,
            rechecks: 0,
            now: Instant::now(),
        }
    }

    fn prove(&mut self, table: &Table) -> Result<(&'static str, bool), Failure> {
        prove_image(table, self.pid, self.started, self.mapped_file, self)
    }

    /// Whether this proof read the bytes, after which the counts start anew.
    fn read_bytes(&mut self) -> bool {
        let (blocks, signatures) = (
            std::mem::take(&mut self.blocks),
            std::mem::take(&mut self.signatures),
        );
        assert_eq!(blocks > 0, signatures > 0, "only a part was read again");
        blocks > 0
    }
}

impl ImageReads for Program {
    type File = u8;
    type Stamp = u32;
    type Contents = &'static str;
    type Facts = &'static str;
    type Prefix = usize;
    type Error = Failure;

    fn stamp(&mut self) -> Result<u32, Failure> {
        Ok(self.stamp)
    }

    fn change_number(&mut self) -> Option<i64> {
        self.change_number
    }

    fn contents(&mut self, prefix: &mut usize) -> Result<&'static str, Failure> {
        while *prefix < BLOCKS {
            self.time = self.time.checked_sub(1).ok_or(Failure::Deadline)?;
            self.blocks += 1;
            *prefix += 1;
        }
        Ok(self.bytes)
    }

    fn folder_writable(&mut self) -> Result<bool, Failure> {
        self.folders += 1;
        Ok(self.writable)
    }

    fn signature(&mut self, contents: &'static str) -> Result<&'static str, Failure> {
        self.signatures += 1;
        self.signature.map(|()| contents)
    }

    fn contents_of(facts: &'static str) -> &'static str {
        facts
    }

    fn now(&self) -> Instant {
        self.now
    }

    fn recheck_logon(&mut self) -> Result<(), Failure> {
        self.rechecks += 1;
        self.logon
    }

    fn out_of_time(error: &Failure) -> bool {
        *error == Failure::Deadline
    }
}

#[test]
fn a_second_proof_of_the_same_program_reads_no_bytes_but_the_folder_and_logon_again() {
    let table = Table::new();
    let mut program = Program::new(1);
    assert_eq!(program.prove(&table), Ok(("first", true)));
    assert!(program.read_bytes());
    program.writable = false;
    assert_eq!(program.prove(&table), Ok(("first", false)));
    assert!(
        !program.read_bytes(),
        "the second proof read the file again"
    );
    assert_eq!((program.folders, program.rechecks), (2, 2));
    program.logon = Err(Failure::Unreadable);
    assert_eq!(
        program.prove(&table),
        Err(Failure::Unreadable),
        "an entry hid a changed logon"
    );
}

#[test]
fn a_signature_is_read_again_after_ten_minutes_and_the_hash_is_kept() {
    let table = Table::new();
    let mut program = Program::new(1);
    program.prove(&table).unwrap();
    assert!(program.read_bytes());
    let minute = Duration::from_secs(60);
    program.now += 10 * minute - Duration::from_millis(1);
    program.prove(&table).unwrap();
    assert_eq!((program.blocks, program.signatures), (0, 0));

    // The certificate was withdrawn. The program loses its name, also when it
    // is asked for again.
    program.now += Duration::from_millis(1);
    for failure in [Failure::Unreadable, Failure::Deadline] {
        program.signature = Err(failure);
        assert_eq!(program.prove(&table), Err(failure));
    }
    assert_eq!((program.blocks, program.signatures), (0, 2));

    // A signature that is proven again counts for another ten minutes.
    program.signature = Ok(());
    assert_eq!(program.prove(&table), Ok(("first", true)));
    program.now += 9 * minute;
    assert_eq!(program.prove(&table), Ok(("first", true)));
    assert_eq!((program.blocks, program.signatures), (0, 3));
    program.now += minute;
    program.prove(&table).unwrap();
    assert_eq!((program.blocks, program.signatures), (0, 4));
}

#[test]
fn only_an_equal_key_uses_the_entry() {
    type Change = fn(&mut Program);
    let changes: [(&str, Change); 5] = [
        ("another creation time", |program| program.started += 1),
        ("another mapped file", |program| program.mapped_file += 1),
        ("another stamp", |program| program.stamp += 1),
        ("another change number", |program| {
            program.change_number = Some(1235)
        }),
        ("another process", |program| program.pid += 1),
    ];
    for (name, change) in changes {
        let table = Table::new();
        let mut program = Program::new(1);
        program.prove(&table).unwrap();
        assert!(program.read_bytes());
        program.bytes = "second";
        change(&mut program);
        assert_eq!(program.prove(&table), Ok(("second", true)), "{name}");
        assert!(program.read_bytes(), "{name} used the old entry");
    }
}

#[test]
fn the_entry_of_an_earlier_process_goes_when_its_pid_is_proven_again() {
    let table = Table::new();
    let mut old = Program::new(1);
    old.prove(&table).unwrap();
    let mut new = Program::new(1);
    new.started += 1;
    new.signature = Err(Failure::Unreadable);
    assert_eq!(new.prove(&table), Err(Failure::Unreadable));
    assert!(table.lock().is_empty(), "the earlier process is still kept");
}

#[test]
fn a_failed_reading_is_read_again_from_the_start() {
    let table = Table::new();
    let mut program = Program::new(1);
    program.signature = Err(Failure::Unreadable);
    assert_eq!(program.prove(&table), Err(Failure::Unreadable));
    assert_eq!(program.blocks, BLOCKS);
    program.read_bytes();
    program.signature = Ok(());
    assert_eq!(program.prove(&table), Ok(("first", true)));
    assert_eq!(program.blocks, BLOCKS, "a failed reading left something");
}

#[test]
fn an_interrupted_hash_goes_on_where_it_stopped_but_only_for_the_same_file() {
    let table = Table::new();
    let mut program = Program::new(1);
    program.time = 3;
    assert_eq!(program.prove(&table), Err(Failure::Deadline));
    assert_eq!(program.blocks, 3);
    program.blocks = 0;
    program.time = usize::MAX;
    assert_eq!(program.prove(&table), Ok(("first", true)));
    assert_eq!(program.blocks, BLOCKS - 3);

    let mut changed = Program::new(2);
    changed.time = 3;
    assert_eq!(changed.prove(&table), Err(Failure::Deadline));
    changed.blocks = 0;
    changed.time = usize::MAX;
    changed.change_number = Some(1235);
    assert_eq!(changed.prove(&table), Ok(("first", true)));
    assert_eq!(changed.blocks, BLOCKS, "two files were mixed in one hash");
}

#[test]
fn without_change_numbers_only_a_program_the_person_cannot_write_to_is_remembered() {
    let table = Table::new();
    let mut program = Program::new(1);
    program.change_number = None;
    for _ in 0..2 {
        program.prove(&table).unwrap();
        assert!(program.read_bytes(), "a writable program was remembered");
    }
    program.writable = false;
    program.prove(&table).unwrap();
    assert!(program.read_bytes());
    assert_eq!(program.prove(&table), Ok(("first", false)));
    assert!(!program.read_bytes());
    program.writable = true;
    program.bytes = "second";
    assert_eq!(program.prove(&table), Ok(("second", true)));
    assert!(
        program.read_bytes(),
        "an entry outlived the folder's protection"
    );
}

#[test]
fn a_file_that_changes_while_it_is_read_is_not_remembered() {
    struct Changing(Program);
    impl ImageReads for Changing {
        type File = u8;
        type Stamp = u32;
        type Contents = &'static str;
        type Facts = &'static str;
        type Prefix = usize;
        type Error = Failure;
        fn stamp(&mut self) -> Result<u32, Failure> {
            self.0.stamp()
        }
        fn change_number(&mut self) -> Option<i64> {
            self.0.change_number()
        }
        fn contents(&mut self, prefix: &mut usize) -> Result<&'static str, Failure> {
            self.0.contents(prefix)
        }
        fn folder_writable(&mut self) -> Result<bool, Failure> {
            self.0.folder_writable()
        }
        fn signature(&mut self, contents: &'static str) -> Result<&'static str, Failure> {
            self.0.change_number = self.0.change_number.map(|number| number + 1);
            self.0.signature(contents)
        }
        fn contents_of(facts: &'static str) -> &'static str {
            facts
        }
        fn now(&self) -> Instant {
            self.0.now
        }
        fn recheck_logon(&mut self) -> Result<(), Failure> {
            self.0.recheck_logon()
        }
        fn out_of_time(error: &Failure) -> bool {
            Program::out_of_time(error)
        }
    }
    let table = Table::new();
    let mut changing = Changing(Program::new(1));
    prove_image(&table, 1, 77, 5, &mut changing).unwrap();
    assert!(table.lock().is_empty());
}

#[test]
fn a_full_table_drops_its_oldest_program() {
    let table = Table::new();
    let last = CAPACITY as u32 + 1;
    for pid in 1..=last {
        Program::new(pid).prove(&table).unwrap();
    }
    assert_eq!(table.lock().len(), CAPACITY);
    for (pid, read_again) in [(last, false), (2, false), (1, true)] {
        let mut program = Program::new(pid);
        program.prove(&table).unwrap();
        assert_eq!(program.read_bytes(), read_again, "process {pid}");
    }
}

#[test]
fn an_inventory_that_ran_out_of_time_completes_on_a_later_try() {
    let table = Table::new();
    let programs = 14;
    // The time of one try reads fewer than four programs.
    let time = 3 * BLOCKS + 2;
    let mut tries = 0;
    loop {
        tries += 1;
        assert!(tries < 10, "the inventory starts over on every try");
        let mut left = time;
        let complete = (1..=programs).all(|pid| {
            let mut program = Program::new(pid);
            program.time = left;
            let proven = program.prove(&table);
            left = program.time;
            assert!(matches!(proven, Ok(_) | Err(Failure::Deadline)));
            proven.is_ok()
        });
        if complete {
            break;
        }
    }
    // Nothing is hashed twice, so the tries only share the work out.
    assert_eq!(tries, (programs as usize * BLOCKS).div_ceil(time));
}

#[test]
fn a_reading_that_succeeds_after_its_caller_gave_up_is_remembered() {
    static WORKER: Worker = Worker::new();
    static TABLE: Table = Table::new();
    static RELEASED: AtomicBool = AtomicBool::new(false);
    static READ: AtomicUsize = AtomicUsize::new(0);
    let long = Duration::from_secs(20);
    let prove = move |slow: bool| {
        move || {
            let mut program = Program::new(1);
            let end = Instant::now() + long;
            while slow && !RELEASED.load(Ordering::Acquire) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(1));
            }
            let proven = program.prove(&TABLE);
            READ.fetch_add(program.blocks, Ordering::AcqRel);
            proven
        }
    };
    let first = WORKER.run(
        Instant::now() + Duration::from_millis(50),
        prove(true),
        drop,
    );
    assert_eq!(first, Err(WorkerError::Deadline));
    let retry = std::thread::spawn(move || WORKER.run(Instant::now() + long, prove(false), drop));
    RELEASED.store(true, Ordering::Release);
    assert_eq!(retry.join().unwrap(), Ok(Ok(("first", true))));
    assert_eq!(
        READ.load(Ordering::Acquire),
        BLOCKS,
        "the late success was read again"
    );
}
