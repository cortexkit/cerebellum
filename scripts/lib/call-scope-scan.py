#!/usr/bin/env python3
"""Keep the six call task-locals writable only through the call-scope owner."""

import importlib.util
from pathlib import Path
import sys

# Share the Rust lexer, but scan all source rather than its test-only regions.
sys.dont_write_bytecode = True
LEXER_PATH = Path(__file__).with_name("durable-journal-scan.py")
SPEC = importlib.util.spec_from_file_location("durable_journal_scan", LEXER_PATH)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError(f"could not load shared Rust source scanner at {LEXER_PATH}")
RUST = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RUST)

OWNER = Path("crates/cerebellum/src/terminal_arbiter.rs")
LAUNCH_OWNER = Path("crates/cerebellum/src/terminal_arbiter/desktop_launch.rs")
MODULE = OWNER.parent
BROWSER_TEST = Path("crates/cerebellum-browser/src/test_call.rs")
CHROME_ROOT = Path("crates/cerebellum-chrome/src")
CHROME_OWNER = CHROME_ROOT / "user_browser/call.rs"
ABILITY_ROOT = Path("crates/cerebellum-ability-service/src")
ABILITY_OWNER = ABILITY_ROOT / "ability/call.rs"
AGENT_DATA_ROOT = Path("crates/cerebellum-agent-data/src")
RELEASE = Path("scripts/release-build.sh")
ABILITY_FIXTURE_PATH = ["cerebellum_ability_service", ":", ":", "for_tests"]
MODULE_FIXTURE_CFGS = ("test", "module_fixtures")
ABILITY_FIXTURE_CFGS = ("feature=test-support", "app_commands_test_support")
RELEASE_TEST_KEY_REFUSAL = """if [[ ${CEREBELLUM_APP_COMMANDS_REVIEW_REVISION:-} == app-commands-ci ]]; then
  echo 'error: the app commands test review key cannot be used for release.' >&2
  exit 1
fi"""
SLOT_PATHS = (
    "CALL_TERMINAL",
    "CURRENT_CALL",
    "crate::computer_capability::call::DESKTOP_CALL",
    "crate::user_browser::call::CHROME_CALL",
    "crate::ability::call::ABILITY_CALL",
    "crate::grant_enforcement::PERMISSION_CALL",
)
# The mode is stamped by the inbound dispatcher and the browser arm of the
# ability bridge. It is not derived from the terminal arbiter.
MODE_OWNER = Path("crates/cerebellum-core/src/call_context.rs")
MODE_INSTALLERS = {
    MODULE / "lib.rs",
    ABILITY_ROOT / "ability_runtime/bridge.rs",
}
FILING_OWNER = MODULE / "tool_dispatch/filing_scope.rs"
MODE_SCOPE = [".", "scope", "(", "facts", ".", "call_mode", ".", "clone", "(", ")", ","]
SLOTS = (*tuple(path.rsplit("::", 1)[-1] for path in SLOT_PATHS), "CALL_MODE")
INSTALLERS = {"scope_call": "scope", "scope_call_sync": "sync_scope"}
OPENERS = {"(", "[", "{"}


def words_of(tokens):
    # A literal is neither punctuation nor an identifier, even if its text is.
    return [text if kind != "lit" else "<literal>" for kind, text, _ in tokens]


# Mail filing runs in a task of its own. A new task loses the call's mode;
# this helper may copy that same mode, but may not accept or invent one.
FILING_MODE = words_of(RUST.tokenize("""
fn inherit_mode(task: BoxFuture<'static, ()>) -> BoxFuture<'static, ()> {
    match CALL_MODE.try_with(Clone::clone) {
        Ok(mode) => Box::pin(CALL_MODE.scope(mode, task)),
        Err(_) => task,
    }
}
"""))

BROWSER_TEST_CFG = words_of(RUST.tokenize("#![cfg(test)]"))
BROWSER_TEST_INSTALLER = words_of(RUST.tokenize("""
    pub(crate) fn scope_call_sync<T>(terminal: Arc<TestCall>, work: impl FnOnce() -> T) -> T {
        CURRENT_CALL.sync_scope(terminal, work)
    }
"""))


# Only this list of slots may reach the recursive installer. Pin the recursion
# too, so checking the list cannot pass if the macro stops nesting all of it.
OWNER_MACRO = words_of(RUST.tokenize("""
macro_rules! call_scope {
    ($method:ident, $terminal:ident, $work:expr) => {
        call_scope!(@nest $method, $terminal, $work;
            """ + ", ".join(SLOT_PATHS) + """)
    };
    (@nest $method:ident, $terminal:ident, $work:expr; $last:path) => {
        $last.$method($terminal, $work)
    };
    (@nest scope, $terminal:ident, $work:expr; $first:path, $($rest:path),+) => {
        $first.scope($terminal.clone(), call_scope!(@nest scope, $terminal, $work; $($rest),+))
    };
    (@nest sync_scope, $terminal:ident, $work:expr; $first:path, $($rest:path),+) => {
        $first.sync_scope($terminal.clone(), || call_scope!(@nest sync_scope, $terminal, $work; $($rest),+))
    };
}
"""))


def level_indices(tokens, words, start, end):
    """Visit one delimiter level, including the opening token of each group."""
    while start < end:
        yield start
        if words[start] in OPENERS:
            start = RUST._matching(tokens, start)
        start += 1


def owner_uses(tokens, words, report):
    """Return the allowed slot and macro tokens in the sole owner file."""
    allowed = set()
    top = list(level_indices(tokens, words, 0, len(words)))
    macros = [i for i in top if words[i:i + 3] == ["macro_rules", "!", "call_scope"]]
    if len(macros) != 1:
        report(macros[0] if macros else 0, "expected one call_scope! definition")
    else:
        start = macros[0]
        end = start + len(OWNER_MACRO)
        if words[start:end] == OWNER_MACRO:
            allowed.update(range(start, end))
        else:
            report(start, "call_scope! must nest exactly these slots in order for scope "
                   f"and sync_scope: {', '.join(SLOTS)}")

    for name, method in INSTALLERS.items():
        functions = [i for i in top if words[i:i + 2] == ["fn", name]]
        if len(functions) != 1:
            report(functions[0] if functions else 0, f"expected one {name} function")
            continue
        start = functions[0]
        body = next((i for i in top if i > start and words[i] in ("{", ";")), None)
        if body is None or words[body] != "{":
            report(start, f"missing body of {name}")
            continue
        end = RUST._matching(tokens, body)
        calls = [i for i in range(body + 1, end) if words[i] == "call_scope"]
        if (len(calls) != 1 or words[calls[0] - 1] == ":"
                or not any(words[calls[0] + 1:calls[0] + 5] == ["!", opener, method, ","]
                           for opener in OPENERS)):
            report(start, f"expected one call_scope!({method}, ...) in {name}")
        else:
            allowed.add(calls[0])
    return allowed


def filing_mode_uses(tokens, words, report):
    top = level_indices(tokens, words, 0, len(words))
    starts = [i for i in top if words[i:i + 2] == ["fn", "inherit_mode"]]
    if len(starts) == 1:
        start = starts[0]
        end = start + len(FILING_MODE)
        if words[start:end] == FILING_MODE:
            return set(range(start, end))
    report(starts[0] if starts else 0, "expected inherit_mode to scope only the inherited CALL_MODE")
    return set()


def imported_slots(tokens, words, start):
    # A use tree has only identifiers and these separators. Stop at other
    # punctuation so an impl Trait `use<...>` is not mistaken for an import.
    end = start + 1
    while end < len(words) and (
            tokens[end][0] == "ident" or words[end] in {":", ",", "{", "}", "*"}):
        end += 1
    if words[end:end + 1] == [";"]:
        for i in range(start + 1, end):
            if words[i] in SLOTS and words[i - 1] != "as" and words[i + 1] in {",", "}", ";"}:
                yield i


def declared_slots(tokens, words, start):
    if words[start:start + 5] != ["tokio", ":", ":", "task_local", "!"]:
        return
    # Accept ::tokio and tokio, but not another module's path to tokio.
    if start >= 3 and words[start - 2:start] == [":", ":"] and tokens[start - 3][0] == "ident":
        return
    opener = start + 5
    if opener >= len(words) or words[opener] not in OPENERS:
        return
    end = RUST._matching(tokens, opener)
    for i in level_indices(tokens, words, opener + 1, end):
        if (words[i] == "static" and i + 2 < end
                and words[i + 1] in SLOTS and words[i + 2] == ":"):
            yield i + 1


def production_paths(files, test_cfgs=("test",)):
    scans = {path.resolve(): RUST.scan_structure(path, strict_test=True, strict_test_cfgs=test_cfgs)
             for path in files}
    # A test module gives its descendants the same cfg restriction. If a file
    # is also included through a non-test path, check its own attributes.
    children = {path: [] for path in scans}
    referred = set()
    for path, scan in scans.items():
        for name, explicit, in_test, enclosing in scan.modules:
            target = RUST.module_file(path, name, explicit, enclosing)
            if target is not None and target.resolve() in scans:
                children[path].append((target.resolve(), in_test))
                referred.add(target.resolve())
    pending = [path for path, scan in scans.items()
               if path not in referred or scan.path.name in ("lib.rs", "main.rs")]
    production = set()
    while pending:
        path = pending.pop()
        if path not in production:
            production.add(path)
            pending.extend(child for child, in_test in children[path] if not in_test)
    return scans, production


def missing_ability_fixture_refusals(root):
    script = (root / RELEASE).read_text(encoding="utf-8") if (root / RELEASE).is_file() else ""
    feature_list = script.split("\nreadonly TEST_FEATURES=(\n", 1)[-1].split("\n)", 1)[0]
    if "\nreadonly TEST_FEATURES=(\n" not in script or "  'cerebellum test-support'" not in feature_list.splitlines():
        yield f"{RELEASE}: release must forbid cerebellum test-support"
    if RELEASE_TEST_KEY_REFUSAL not in script:
        yield f"{RELEASE}: release must refuse the app commands test review key"


def fixture_uses(root, paths):
    files = [path for path in paths if path.relative_to(root).is_relative_to(MODULE)]
    # build.rs admits module_fixtures only for tests, not in shipping builds.
    scans, production = production_paths(files, MODULE_FIXTURE_CFGS)
    ability_scans, ability_production = production_paths(files, (*MODULE_FIXTURE_CFGS, *ABILITY_FIXTURE_CFGS))
    for path in sorted(production):
        scan = scans[path]
        words = words_of(scan.tokens)
        for i, (kind, word, line) in enumerate(scan.tokens):
            if kind == "ident" and word == "for_tests" and not RUST.scan_in_regions(scan, i):
                if (words[i - 3:i + 1] == ABILITY_FIXTURE_PATH
                        and (path not in ability_production or RUST.scan_in_regions(ability_scans[path], i))):
                    yield from missing_ability_fixture_refusals(root)
                    continue
                yield (f"{scan.path.relative_to(root)}:{line}: "
                       "for_tests requires cfg(test) or cfg(module_fixtures)")


def agent_data_fixture_uses(root, paths):
    # The shared build script refuses agent_data_fixtures in shipping builds.
    files = [path for path in paths if path.relative_to(root).is_relative_to(AGENT_DATA_ROOT)]
    scans, production = production_paths(files, ("test", "agent_data_fixtures"))
    for path in sorted(production):
        scan = scans[path]
        for i, (kind, word, line) in enumerate(scan.tokens):
            if kind == "ident" and word == "for_tests" and not RUST.scan_in_regions(scan, i):
                yield (f"{scan.path.relative_to(root)}:{line}: "
                       "for_tests requires cfg(test) or cfg(agent_data_fixtures)")


def browser_test_use(root, paths, tokens, words):
    # Browser unit tests supply a fake current call without the dispatcher's
    # call-lifetime checks. A build linked by another crate's tests must still
    # use the real dispatcher, even when browser fixtures are enabled.
    if words[:len(BROWSER_TEST_CFG)] != BROWSER_TEST_CFG or words.count("sync_scope") != 1:
        return set()
    files = [path for path in paths if path.relative_to(root).is_relative_to(BROWSER_TEST.parent)]
    _, production = production_paths(files)
    if (root / BROWSER_TEST).resolve() in production:
        return set()
    for i in level_indices(tokens, words, 0, len(words)):
        if words[i:i + len(BROWSER_TEST_INSTALLER)] == BROWSER_TEST_INSTALLER:
            return {i + BROWSER_TEST_INSTALLER.index("CURRENT_CALL")}
    return set()


def scan(root):
    paths = sorted(root.glob("crates/*/src/**/*.rs"))
    if not paths:
        print("crates:1: no Rust source found under crates/*/src", file=sys.stderr)
        return 1
    declarations = {name: [] for name in SLOTS}
    mode_scopes = {path: 0 for path in MODE_INSTALLERS}
    errors = list(fixture_uses(root, paths))
    errors.extend(agent_data_fixture_uses(root, paths))
    for path in paths:
        relative = path.relative_to(root)
        try:
            source = path.read_text(encoding="utf-8")
        except (OSError, UnicodeError) as error:
            errors.append(f"{relative}:1: could not read Rust source: {error}")
            continue
        if relative not in (OWNER, FILING_OWNER) and not relative.is_relative_to(CHROME_ROOT) and not any(
                name in source for name in (*SLOTS, "call_scope", "of_generation")):
            continue
        tokens = RUST.tokenize(source)
        words = words_of(tokens)

        def report(index, message):
            line = tokens[index][2] if tokens else 1
            errors.append(f"{relative}:{line}: {message}")

        allowed = owner_uses(tokens, words, report) if relative == OWNER else set()
        if relative == FILING_OWNER:
            allowed.update(filing_mode_uses(tokens, words, report))
        if relative == BROWSER_TEST:
            allowed.update(browser_test_use(root, paths, tokens, words))
        for i, word in enumerate(words):
            if word == "use":
                allowed.update(imported_slots(tokens, words, i))
            elif word == "tokio":
                for slot in declared_slots(tokens, words, i):
                    declarations[words[slot]].append(f"{relative}:{tokens[slot][2]}")
                    if words[slot] == "CALL_MODE" and relative != MODE_OWNER:
                        report(slot, f"only {MODE_OWNER} may declare CALL_MODE")
                    if words[slot] == "CHROME_CALL" and relative != CHROME_OWNER:
                        report(slot, f"only {CHROME_OWNER} may declare CHROME_CALL")
                    if words[slot] == "ABILITY_CALL" and relative != ABILITY_OWNER:
                        report(slot, f"only {ABILITY_OWNER} may declare ABILITY_CALL")
                    allowed.add(slot)

        for i, word in enumerate(words):
            if i in allowed:
                continue
            if relative.is_relative_to(CHROME_ROOT) and word in ("from_accepted", "from_inbound"):
                report(i, "Chrome receives a live call from the inbound dispatcher; it does not construct one")
            if (relative != LAUNCH_OWNER and word == "LaunchPermit"
                    and words[i + 1:i + 4] == [":", ":", "of_generation"]):
                report(i, f"only {LAUNCH_OWNER} may assign a launch permit's generation")
            if word == "call_scope":
                report(i, "call_scope! is private to the two call-scope installers")
            elif (word == "CALL_MODE" and relative in MODE_INSTALLERS
                    and words[i + 1:i + 1 + len(MODE_SCOPE)] == MODE_SCOPE):
                mode_scopes[relative] += 1
            elif word in SLOTS and words[i + 1:i + 4] not in (
                    [".", "with", "("], [".", "try_with", "("]):
                report(i, f"unexpected use of {word}; outside call_scope! only its "
                       "declaration, unaliased imports and .with()/.try_with() reads are allowed")

    if not (root / OWNER).is_file():
        errors.append(f"{OWNER}:1: missing call-scope owner")
    if not (root / FILING_OWNER).is_file():
        errors.append(f"{FILING_OWNER}:1: missing Mail filing mode owner")
    for path, count in sorted(mode_scopes.items()):
        if count != 1:
            errors.append(f"{path}:1: expected one CALL_MODE scope using the accepted call mode")
    for name, locations in declarations.items():
        if not locations:
            errors.append(f"{OWNER}:1: missing tokio::task_local! declaration for {name}")
        for location in locations[1:]:
            errors.append(f"{location}: duplicate tokio::task_local! declaration for {name} "
                          f"(first at {locations[0]})")
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print(f"Call-scope scan passed: {len(SLOTS)} slots, 2 arbiter installers, "
          f"{len(MODE_INSTALLERS) + 1} mode installers, {len(paths)} Rust source files")
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(f"usage: {Path(sys.argv[0]).name} ROOT")
    sys.exit(scan(Path(sys.argv[1])))
