# Working in cerebellum

Read this before you change code here. Each rule comes from a defect a worker shipped.

## Gates

The file-size check keeps tracked hand-written Rust source under 5,000 lines and prevents already larger files from growing. Before adding to a baselined file, split something out first or ask the agent that assigned the work.

Don't run the fast gate (`scripts/fast-gate.sh`) or the full gate (`scripts/rust-test-gate.sh`). The head runs the fast gate when it merges your delivery, so running it yourself only doubles the wait: on 31 Oct and 1 Nov, workers spent most of each hour watching gate halves the head then ran again.

Run only what your change needs, and keep each run to minutes:

- **Tests:** the filtered tests for the files and behaviour you changed, by module path or test name. For a bug fix, also show once that its new test fails without the fix.
- **Tests that start the program itself** (`--test it`, `--test desktop`) never run on a Mac with their build folder under `/Volumes`: macOS then asks the person at that Mac whether `ck-cerebellum` may read a removable volume.
- **Compiler:** the lints need Rust 1.101.0, the version in `release-build.sh`. The build servers can have an older one on a read-only path. Then ask for the network (`linux,4c,12gb,net`) and install it inside the job: `export RUSTUP_HOME="$PWD/target/rustup"; rustup toolchain install 1.101.0 --profile minimal -c clippy,rustfmt --no-self-update`.
- **Lint:** `cargo clippy --locked -p <crate> --all-targets -- -D warnings` for the crates you changed, on Linux, plus `--target x86_64-pc-windows-gnu` if the change touches code that builds on Windows. Run these on the build server with your bash tool's `runon: "linux,8c"`. A 16-vCPU job waits for a whole free build server. If an 8-vCPU job is still queued after 10 minutes, cancel it and run it at `linux,4c`, which fits on a busy server. Run one cargo job at a time per runner, but a Linux build-server job and a remote Mac job may run at the same time: they don't share a checkout or a target.
- **macOS:** if your change touches code that builds or runs only on macOS, run macOS clippy for that crate and its macOS tests on the remote Mac (`runon: "macos"`). Linux never compiles that code, so the Linux build server can't check it. The remote Mac runs two jobs at a time, so give a job an hour or more of timeout rather than cancelling it while it waits in the queue. Each job gets a fresh macOS VM with no GUI session, no privacy permissions, no login keychain and no network unless you ask for it.
- **Formatting:** `cargo fmt --check`.
- **Repository scans:** before you deliver, run `RUST_TEST_GATE_SCANS_ONLY=1 bash scripts/rust-test-gate.sh` on Linux (`runon: "linux,4c,12gb"`). This includes the format-floor test, which builds `cerebellum`'s `format_versions` example. Run it in the same job as the two tests below so Cargo can reuse the build. Do not supply a binary from a different revision.
- **Test isolation:** run `cargo test --locked -p cerebellum --test it tests_never_headed::` and `cargo test --locked -p cerebellum --test it no_runtime_output::`. If you touched `cerebellum-linux`, `cerebellum-windows` or `cerebellum-macos`, also run that crate's `cargo test --locked -p <crate> --test it thin_seam::`: those crates only report readings, and a public function that compares, verifies or decides belongs in the platform-neutral crates. If your change adds or moves a test that starts a program on Windows, also run `CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION=windows-browser-ci CLIPPY_CONF_DIR=.github/windows-spawn-clippy cargo clippy --locked --workspace --all-targets --target x86_64-pc-windows-gnu -- -D clippy::disallowed_methods`.
- **Native Windows and Linux desktops:** GitHub's hosted runners are the only place some fixtures run (real Chrome on Windows, an X11 or Wayland desktop, root-owned package databases). You can't push, so give the head the commit and the exact test name; the head pushes it and sends back the result.
- **Pinned surfaces:** some tests pin what cerebellum announces, far from the code that changes it. If you change the HELLO manifest (`manifest.rs`: capabilities, roles, operations), `management::OPERATIONS`, or a tool definition, also run these on Linux and, when the change builds on macOS, on this Mac: `cargo test --locked -p cerebellum --lib hello_manifest` and `cargo test --locked -p cerebellum --test conformance`. If one fails only because of your intended addition, update the pin. In a historical comparison, remove exactly your addition rather than repinning the older digest. If you change a budget, also run `cargo test --locked -p cerebellum --lib budgets`.

Never run test binaries or heavy builds on this Mac: Ufuk works on it (his ruling, 11 Dec 2026). Linux checks go to the build server, macOS checks to the remote Mac. Tests that need a real GUI session (synthetic CGEvent input, the window server, accessibility) hang or can't run in the remote VM. If your change needs one of those, stop and ask the head, who decides where it runs.

Build-server Linux jobs can't change tracked files (from 2 Nov 2026): a write, `sed -i`, formatter or golden rewrite in a job fails with "Operation not permitted". So for a red-first proof, undo the fix in your local checkout (or a scratch copy under `$TMPDIR`), run the test, then restore it; never edit a tracked file inside the job, or the test runs against the fix and reads as a false red-first result. Regenerate tracked fixtures locally, or name them in the job's `return_paths`. Keep cargo `--locked` and use `cargo fmt --check` in jobs.

If a test you didn't touch fails, rerun that one test by name on the base commit; never rerun a whole suite. A filtered run that takes longer than about 15 minutes means the filter is too broad. If a check can't run in your sandbox, name it in your report rather than skipping it silently.

## Standing approvals

Start work as soon as you have read the brief. A brief's fence limits what you change, never when you start. Do these without asking, and list each one in your report with the reason:

- Fix tests, fixtures, test doubles and `examples/` that your change breaks, outside the fence included, as long as their assertions keep their meaning. Never loosen an assertion to make it pass.
- Add narrow plumbing (a parameter, a field or a call site) in a file next to the fence when the change can't reach its target otherwise.
- Regenerate a pin when its output changes only because of your stated change: digest pins in tests, the `profile/mod.rs` self-digest, goldens and fixtures produced by their generators.
- Add `#[cfg(test)]` hooks and test-only seams.
- Rebase onto `origin/main` and resolve conflicts by keeping both sides' intent.
- Run builds and tests remotely as needed, at 8 vCPUs.

These still come to the head before you change them:

- the advertised tool definitions and any agent-visible wording in them;
- stored formats, migrations and format floors;
- a new outcome or reason word in a vocabulary;
- anything that loosens a security, consent or credential check;
- dependencies and lockfiles.

## Some computer-plane tests run only on macOS

`crates/cerebellum-desktop/src/computer_capability/` compiles on every platform. Many of its tests and the module's tests under `crates/cerebellum/src/desktop_tests/`, and all of `cerebellum-macos`, run only on macOS. The Linux build server runs only the platform-neutral ones. A test that relies on macOS behaviour, such as macOS's own keyboard shortcuts, needs `#[cfg(target_os = "macos")]`, or it fails on Linux.

- For any change there, run macOS clippy and the touched macOS tests on the remote Mac (`runon: "macos"`). Tests that drive the window server or synthetic input need a GUI session the remote VM lacks: ask the head before running those anywhere.
- The test `computer_consent_wire_tests::stack_tests::a_computer_consent_call_fits_half_a_default_thread_stack` runs a real call on a 1 MiB thread. When a future on the serve path grows too large, the whole test binary aborts with "fatal runtime error: stack overflow" and names no test. To find it, run each test alone with the binary's `--exact` flag. Box the future that grew (`Box::pin`) where it is created. Never raise a stack size.
- Code used only on macOS is dead code on Linux, and Linux clippy with `-D warnings` refuses it.

## Verification scope

- For a bug fix, add a test that fails without the fix and show that once; otherwise run only the filtered tests for what you touched. Do not deliberately break working code for extra proofs, run full suites, or repeat runs.
- Never pipe a command through `grep`, `head` or `tail` without `set -o pipefail`. The pipe can hide the command's exit status.

## What must not change by accident

- The advertised tool definitions (`flat_tools.rs` and the tool catalog) are part of every agent's prompt cache. Don't change them unless the brief says so. The catalog byte tests must stay unchanged.
- Never edit a published vocabulary file. Mint the next revision, following the last mint.
- `crates/cerebellum/src/profile/mod.rs` embeds a digest of its own source. After any edit to it, refresh the pin in `crates/cerebellum/resources/ck-browser-profile-registry-v1.json` last.

## Tests never touch the operator's state

- Tests never read `~/.config/cortexkit/cerebellum.jsonc` and never write the live journal. Use the isolated constructors (`JournalMode::Isolated`, `new_in_memory`).
- Test binaries that relaunch themselves, and fixture executables, go under `/tmp`, never `$TMPDIR` or the build folder.

## Desk probes

A desk probe is an `examples/` program that drives real windows. Workers build desk probes but never run them. The head runs them with the person, after an announced notice.

- **Feature:** build behind `--features desk-probe`.
- **Approval:** refuse to run unless `CK_DESK_PROBE_APPROVED=1`.
- **Scratch data:** require an explicit `XDG_DATA_HOME` that is an existing owner-only (0700), non-symlink directory under `/tmp/cereb-desk/`. Exit with code 2 when it is missing, so a probe never reads or writes the operator's live journals. Leave `HOME` unchanged.
- **Own windows only:** act only on windows the probe opened itself, behind the front app through LaunchServices. Keep them in a 0700 scratch folder with 0600 documents. Close only what the probe proves it launched.
- **No clipboard:** never read, write or restore the shared clipboard.
- **Output:** write it only to `/tmp/cereb-desk/run-*.log`, with no screen text beyond the probe's own scratch text.
