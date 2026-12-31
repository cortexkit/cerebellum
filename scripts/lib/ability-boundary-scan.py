#!/usr/bin/env python3
"""Keep the ability service from acquiring new dependencies on the dispatcher."""

import importlib.util
from pathlib import Path
import sys

sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location(
    "call_scope_scan", Path(__file__).with_name("call-scope-scan.py")
)
SCOPES = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SCOPES)
RUST = SCOPES.RUST

MODULE = Path("crates/cerebellum/src")
LEAVING = set("""
    ability ability_use ability_catalog ability_runtime ability_helper ability_source
    mail_address mail_restrictions mail_threads mail_rule_save photoshop_export
    notes_port organizer_wording
""".split())

# These names already resolve to the lower libraries or their public dependencies.
# For a mixed module, allow only the individual re-exports, never the whole module.
LOWER_PATHS = set("""
    AcceptedBindFacts BrowserConfig BrowserPlane CancelHandle ModuleError RouteIdentity
    RouteSurface TerminalCause Frame Value
    ability_grants agent_grants browser browser_choice browser_launch browser_session
    call_context call_queue computer_capability computer_grants consent_card
    email_rules fleet_permissions grant_enforcement mail_handoffs mail_leftovers mail_restart
    network outlook_guard permission_scope wall_clock_ms control_flags principal_label
    cingulate_client::desk cingulate_client::live_call cingulate_client::wire
    cingulate_client::route::BoxFuture cingulate_client::route::CallError
    cingulate_client::route::CingulateOpener cingulate_client::route::CingulateRoute
""".split())


def path_at(words, i, prefix=()):
    """Expand a path or a grouped Rust import into its leaf paths."""
    if words[i:i + 1] == ["{"]:
        group = []
        i += 1
        while i < len(words) and words[i] != "}":
            leaves, i = path_at(words, i, prefix)
            if words[i:i + 1] == ["as"]:
                i += 2
            if words[i:i + 1] not in ([","], ["}"]):
                raise ValueError("unrecognized crate import")
            group.extend(leaves)
            if words[i] == ",":
                i += 1
        return group, i + 1
    while i < len(words):
        word = words[i]
        if word == "self" and prefix:
            return [prefix], i + 1
        prefix += (word,)
        i += 1
        if words[i:i + 2] != [":", ":"]:
            return [prefix], i
        i += 2
        if words[i:i + 1] == ["{"]:
            return path_at(words, i, prefix)
    return [prefix], i


def accepted(path):
    if path and path[0] in LEAVING:
        return True
    return any("::".join(path[:i]) in LOWER_PATHS for i in range(1, len(path) + 1))


def root_edges(words, i, depth):
    if words[i:i + 3] == ["crate", ":", ":"]:
        return path_at(words, i + 3)[0]
    if words[i:i + 2] == ["use", "crate"] and words[i + 2:i + 4] != [":", ":"]:
        return [()]
    if words[i:i + 2] == ["crate", "as"]:
        return [()]
    if words[i:i + 3] == ["extern", "crate", "self"]:
        return [()]
    if words[i:i + 3] == ["super", ":", ":"] and words[max(0, i - 3):i] != ["super", ":", ":"]:
        steps = 0
        while words[i:i + 3] == ["super", ":", ":"]:
            steps += 1
            i += 3
        if steps == depth:
            return path_at(words, i)[0]
    return []


def leaving_depths(module, scans):
    """Follow production declarations, including modules whose file has a #[path]."""
    lib = module / "lib.rs"
    pending = [
        (RUST.module_file(lib, name, explicit, enclosing), 1)
        for name, explicit, in_test, enclosing in scans[lib].modules
        if not in_test and not enclosing and name in LEAVING
    ]
    depths = {}
    while pending:
        path, depth = pending.pop()
        if path is None or path.resolve() not in scans:
            continue
        path = path.resolve()
        if path in depths:
            continue
        depths[path] = depth
        pending.extend(
            (RUST.module_file(path, name, explicit, enclosing), depth + len(enclosing) + 1)
            for name, explicit, in_test, enclosing in scans[path].modules
            if not in_test
        )
    return depths


def scan(root):
    module = root / MODULE
    scans, production = SCOPES.production_paths(
        sorted(module.rglob("*.rs")), ("test", "app_commands_test_support", "module_fixtures")
    )
    depths = leaving_depths(module, scans)
    checked_mutation = Path("terminal_arbiter.rs")
    bind_proof = Path("tool_dispatch/ability_routes.rs")
    implementations = {"CheckedMutation": (checked_mutation, 0), "BindProof": (bind_proof, 0)}
    for path in sorted(production):
        file = path.relative_to(module)
        tokens = scans[path].tokens
        words = SCOPES.words_of(tokens)
        depth = depths.get(path)
        inline_ends = []
        for i, (_, word, line) in enumerate(tokens):
            if inline_ends and inline_ends[-1] == i:
                inline_ends.pop()
            if RUST.scan_in_regions(scans[path], i):
                continue
            if word == "mod" and words[i + 2:i + 3] == ["{"]:
                inline_ends.append(RUST._matching(tokens, i + 2))
            if depth is not None and word in ("crate", "super", "use", "extern"):
                for edge in root_edges(words, i, depth + len(inline_ends)):
                    if not accepted(edge):
                        yield file, line, "::".join(edge) or "the module root"
            if depth is not None and word in ("from_inbound", "from_accepted"):
                yield file, line, "only the dispatcher may build a LiveCall"
            if word == "CheckedMutation" and file not in {
                Path("ability/call.rs"), checked_mutation,
                Path("terminal_arbiter/ability_call.rs"),
            }:
                yield file, line, "only the terminal arbiter may implement CheckedMutation"
            if word == "impl":
                header_end = RUST._item_end(tokens, i)
                header = words[i + 1:header_end]
                header = header[:header.index("{")] if "{" in header else header
                for trait, (owner, count) in implementations.items():
                    if trait in header and "for" in header and header.index(trait) < header.index("for"):
                        if file != owner:
                            yield file, line, f"only {owner} may implement {trait}"
                        implementations[trait] = owner, count + 1
    for trait, (owner, count) in implementations.items():
        if count != 1:
            yield owner, 1, f"expected one product implementation of {trait}, got {count}"


if __name__ == "__main__":
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    errors = list(scan(root))
    for file, line, name in errors:
        print(f"{MODULE / file}:{line}: {name}", file=sys.stderr)
    if not errors:
        print("Ability boundary: no module-owned product dependencies")
    sys.exit(bool(errors))
