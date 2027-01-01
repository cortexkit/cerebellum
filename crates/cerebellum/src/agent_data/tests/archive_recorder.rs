//! Records the agent-data archive and restore samples that entorhinal pins as
//! `cerebellum-agent-data-archive-v1`.
//!
//! The recording is an ignored test, run on demand:
//!
//! ```text
//! CEREBELLUM_AGENT_DATA_ARCHIVE_RECORDING_OUTPUT=<dir> cargo test --locked -p cerebellum \
//!     --lib agent_data::tests::archive_recorder -- --ignored
//! ```
//!
//! Every request goes through the real route handler (`handle_route_request`),
//! admitted as `reserved:entorhinal`, against the unit tests' fake session
//! door. Each restore scenario starts from its own door and first archives
//! `agent-x` flagged `person_browser`, so every restore reads the same
//! archived item. The test writes one JSON file per sample, the set's README.md and
//! SHA256SUMS into the directory, creating it if needed and replacing files
//! of the same name.
//!
//! When re-recording, update [`RECORDED_AT`] and the README text below to
//! match the code being recorded, then publish the directory as a whole.

const ARCHIVE_CUT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const RESTORE_CUT: &str = "cccccccccccccccccccccccccccccccc";

fn cut(id: &str) -> Value {
    json!({"refs":[{"ref_kind":"agent","ref":AGENT}],"cutId":id})
}

fn archive_release() -> Value {
    let mut release = cut(ARCHIVE_CUT);
    release["archive"] = json!("0123456789abcdef0123456789abcdef");
    release
}

fn restore_step() -> Value {
    let mut step = cut(RESTORE_CUT);
    step["sourceCutId"] = json!(ARCHIVE_CUT);
    step
}
use super::*;
use subc_protocol::FrameType::{Error, Response};

const OUTPUT: &str = "CEREBELLUM_AGENT_DATA_ARCHIVE_RECORDING_OUTPUT";

/// The cerebellum commit whose agent-data behaviour the README describes.
const RECORDED_AT: &str = "42508e087";

/// Samples by name, each `{name, frame, request, reply}`.
#[derive(Default)]
struct Samples(BTreeMap<String, Value>);

impl Samples {
    /// Send `method` with `params` as entorhinal and keep the exchange as the
    /// sample `name`. Scenarios repeat the archive steps, so a name may be
    /// recorded more than once; it must then get the same reply each time.
    async fn record(
        &mut self,
        planes: &Planes,
        name: &str,
        method: &str,
        params: Value,
        expected: FrameType,
    ) -> Value {
        let request = json!({"method":method,"params":params});
        let (ty, reply) = wire(planes, facts("entorhinal"), request.clone()).await;
        assert_eq!(ty, expected, "{name}: {reply}");
        let frame = match ty {
            Response => "response",
            Error => "error",
            other => panic!("{name}: unexpected frame {other:?}"),
        };
        let mut sample = json!({"name":name,"frame":frame,"request":request,"reply":reply});
        // The published files list members in sorted order.
        sample.sort_all_objects();
        if let Some(earlier) = self.0.insert(name.into(), sample.clone()) {
            assert_eq!(earlier, sample, "{name} was answered differently twice");
        }
        reply
    }
}

/// Flag the agent on a new computer and archive it: prepare, export, release
/// to the archive file, then status. The door then publishes the archived
/// item under the restore cut.
async fn archived(samples: &mut Samples) -> (Arc<FakeDoor>, Planes) {
    let door = Arc::new(FakeDoor::default());
    let writer = planes(&door);
    writer
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    let archive = cut(ARCHIVE_CUT);
    let prepared = samples
        .record(
            &writer,
            "archive-prepare",
            "agent_data.prepare",
            archive.clone(),
            Response,
        )
        .await;
    samples
        .record(
            &writer,
            "archive-export",
            "agent_data.export",
            archive.clone(),
            Response,
        )
        .await;
    samples
        .record(
            &writer,
            "archive-release",
            "agent_data.release",
            archive_release(),
            Response,
        )
        .await;
    samples
        .record(
            &writer,
            "archive-status-after-release",
            "agent_data.status",
            archive,
            Response,
        )
        .await;
    seal(&door, RESTORE_CUT, &prepared["result"]);
    (door, writer)
}

/// Run every scenario and return the samples it recorded.
async fn record_all() -> Samples {
    let mut samples = Samples::default();
    let restore = cut(RESTORE_CUT);

    let door = Arc::new(FakeDoor::default());
    samples
        .record(
            &planes(&door),
            "describe",
            "agent_data.describe",
            json!({}),
            Response,
        )
        .await;

    // A computer that never held the agent restores it.
    let (door, _writer) = archived(&mut samples).await;
    let fresh = planes(&door);
    for (name, method, params) in [
        (
            "restore-new-computer-diverged",
            "agent_data.diverged",
            restore.clone(),
        ),
        (
            "restore-new-computer-import",
            "agent_data.import",
            restore_step(),
        ),
        (
            "restore-new-computer-activate",
            "agent_data.activate",
            restore_step(),
        ),
        (
            "restore-new-computer-status",
            "agent_data.status",
            restore.clone(),
        ),
    ] {
        samples.record(&fresh, name, method, params, Response).await;
    }

    // The computer that wrote the archive restores it.
    let (_door, writer) = archived(&mut samples).await;
    for (name, method, params) in [
        (
            "restore-writing-computer-diverged",
            "agent_data.diverged",
            restore.clone(),
        ),
        (
            "restore-writing-computer-import",
            "agent_data.import",
            restore_step(),
        ),
        (
            "restore-writing-computer-activate",
            "agent_data.activate",
            restore_step(),
        ),
    ] {
        samples
            .record(&writer, name, method, params, Response)
            .await;
    }

    // A computer holding other flags of its own imports the archive, then
    // aborts the restore.
    let (door, _writer) = archived(&mut samples).await;
    let receiver = planes(&door);
    receiver
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    for (name, method, params) in [
        ("restore-abort-import", "agent_data.import", restore_step()),
        ("restore-abort", "agent_data.abort", restore_step()),
        ("restore-abort-status", "agent_data.status", restore.clone()),
    ] {
        samples
            .record(&receiver, name, method, params, Response)
            .await;
    }

    // A computer holding the agent's flags with no record of them at any cut.
    let (door, _writer) = archived(&mut samples).await;
    let unrecorded = planes(&door);
    unrecorded
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    samples
        .record(
            &unrecorded,
            "restore-unrecorded-flags-diverged",
            "agent_data.diverged",
            restore.clone(),
            Response,
        )
        .await;

    let door = Arc::new(FakeDoor::default());
    samples
        .record(
            &planes(&door),
            "refused-source-cut-id-on-diverged",
            "agent_data.diverged",
            restore_step(),
            Error,
        )
        .await;
    samples
}

/// The files of the set, by file name: every sample, the README and the
/// SHA256SUMS of both, in the order `shasum -a 256 *.json README.md` lists.
fn files(samples: &Samples) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = samples
        .0
        .iter()
        .map(|(name, sample)| {
            let mut bytes = serde_json::to_vec_pretty(sample).unwrap();
            bytes.push(b'\n');
            (format!("{name}.json"), bytes)
        })
        .collect();
    // `restore-abort-import.json` sorts before `restore-abort.json` by file
    // name, though not by sample name.
    files.sort();
    files.push(("README.md".into(), readme().into_bytes()));
    let sums: String = files
        .iter()
        .map(|(name, bytes)| format!("{}  {name}\n", door::hex(&Sha256::digest(bytes))))
        .collect();
    files.push(("SHA256SUMS".into(), sums.into_bytes()));
    files
}

#[tokio::test]
#[ignore = "generator: writes the sample set into $CEREBELLUM_AGENT_DATA_ARCHIVE_RECORDING_OUTPUT"]
async fn record_archive_and_restore_samples() {
    let dir = PathBuf::from(
        std::env::var_os(OUTPUT).unwrap_or_else(|| panic!("set {OUTPUT} to the output directory")),
    );
    let samples = record_all().await;
    std::fs::create_dir_all(&dir).unwrap();
    for (name, bytes) in files(&samples) {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
}

fn readme() -> String {
    README.replace("{RECORDED_AT}", RECORDED_AT)
}

const README: &str = r#"# cerebellum agent-data archive and restore samples (v1)

Real replies from cerebellum's agent-data participant
(`crates/cerebellum/src/agent_data.rs`), recorded through the module's real
route handler (`handle_route_request`, admitted as `reserved:entorhinal`) with
the unit tests' fake session door. Contract: `cortexkit-role-agent-data`
0.5.1, wire `agent-data/v1`. Recorded from cerebellum `main` at
`{RECORDED_AT}` (checkpoint version 3 writer) by the ignored test
`agent_data::tests::archive_recorder::record_archive_and_restore_samples`:

```text
CEREBELLUM_AGENT_DATA_ARCHIVE_RECORDING_OUTPUT=<dir> cargo test --locked -p cerebellum \
    --lib agent_data::tests::archive_recorder -- --ignored
```

Each file is `{name, frame, request, reply}`: `request` is the
`{method, params}` envelope sent, `frame` is `response` or `error`, and
`reply` is the frame body (`{"result": ...}` or the refusal body). Files are
pretty-printed; member order is serde_json's sorted order.

Synthetic values only: agent ref `agent-x` (ref kind `agent`), archive cut
`bbbb…`, restore cut `cccc…`, archive id `0123456789abcdef0123456789abcdef`.
Each restore scenario starts from its own fake door and first archives
`agent-x` flagged `person_browser`, so all restores read the same archived
item.

| File | What it shows |
|---|---|
| `describe.json` | `archive: true`, `formats.writes.agent` and `reads` = `cerebellum-flags/1`, store `cerebellum-marks/v1` with `sync_class: shared_merged`, and the `carried_import` feature |
| `archive-prepare.json`, `archive-export.json` | the archived cut's one item (flagged agent) |
| `archive-release.json` | archive form of release → `{enforced: true}`; local flags stay, and later local tool calls for the ref are refused `agent_moved` |
| `archive-status-after-release.json` | `released` |
| `restore-new-computer-diverged.json` | no local flags → `at_cut` |
| `restore-new-computer-import.json` | import with `sourceCutId`: item found under the archived cut's sessionRef, read with the restore cutId; the archived flags are held, not yet applied |
| `restore-new-computer-activate.json`, `restore-new-computer-status.json` | `{}` applies the held flags, then `activated` |
| `restore-writing-computer-diverged.json` | the computer that wrote the archive → `at_cut`, answered without door I/O |
| `restore-writing-computer-import.json`, `restore-writing-computer-activate.json` | activate adds the archived flags to the ones already there |
| `restore-abort-import.json`, `restore-abort.json`, `restore-abort-status.json` | abort after a restore import on a computer with flags of its own: `{}`, step `aborted`; the held archived flags are discarded and the local flags stay |
| `restore-unrecorded-flags-diverged.json` | a computer with flags but no record of them at a cut answers `at_cut` without door I/O, as every `diverged` does while the agent's labels are readable |
| `refused-source-cut-id-on-diverged.json` | `sourceCutId` on `diverged` → `invalid_request` |

Behaviour notes for entorhinal:

- `import` reads the archived flags and holds them in the checkpoint;
  `activate` adds them to the local flags (a union, so nothing local is
  lost). `abort` discards the held flags and removes nothing local.
- `sourceCutId` is used only to derive the door sessionRef of the archived
  stream; `session.read` uses the restore's `cutId`. It is part of the saved
  request, so a repeat that adds, drops or changes it is `id_reused`.
- `diverged` never reads the door: the local store merges incoming flags
  with its own, so it answers `at_cut` while the agent's labels are readable
  and `unknown` when they failed to load.
- After either form of `release`, the released agent's tool calls on this
  computer are refused `agent_moved` until a move back or a restore of the
  agent activates here.

Check: `shasum -a 256 -c SHA256SUMS`.
"#;
