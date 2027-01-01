#!/usr/bin/env python3
"""Only the module may vouch for a live route or the permission to make a change."""

import importlib.util
from pathlib import Path
import sys

sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location(
    "call_scope_scan", Path(__file__).with_name("call-scope-scan.py")
)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("could not load the call-scope scanner")
SCOPES = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SCOPES)
RUST = SCOPES.RUST

MODULE = Path("crates/cerebellum/src")
SERVICE = Path("crates/cerebellum-ability-service/src")
OWNERS = {
    "CheckedMutation": MODULE / "terminal_arbiter.rs",
    "BindProof": MODULE / "tool_dispatch/ability_routes.rs",
}


def scan(root):
    counts = dict.fromkeys(OWNERS, 0)
    for crate in (MODULE, SERVICE):
        files = sorted((root / crate).rglob("*.rs"))
        if not files:
            yield crate, 1, "no Rust sources checked"
        for path in files:
            file = path.relative_to(root)
            tokens = RUST.tokenize(path.read_text(encoding="utf-8"))
            words = SCOPES.words_of(tokens)
            for i, word in enumerate(words):
                # The trait signatures are public so the module can implement
                # them. The service must not manufacture a proof, even in a test.
                if crate == SERVICE and word in ("from_inbound", "from_accepted"):
                    yield file, tokens[i][2], "only the dispatcher may build a LiveCall"
                # Count proof implementations by their trait names. Keep those
                # names intact even when importing them through a re-export.
                if word in OWNERS and words[i + 1:i + 2] == ["as"]:
                    yield file, tokens[i][2], f"do not rename the {word} proof trait"
                if word != "impl":
                    continue
                end = RUST._item_end(tokens, i)
                header = words[i + 1:end]
                if "{" in header:
                    header = header[:header.index("{")]
                if "for" not in header:
                    continue
                for trait, owner in OWNERS.items():
                    if trait not in header[:header.index("for")]:
                        continue
                    counts[trait] += 1
                    if file != owner:
                        yield file, tokens[i][2], f"only {owner} may implement {trait}"
    for trait, count in counts.items():
        if count != 1:
            yield OWNERS[trait], 1, f"expected one implementation of {trait}, got {count}"


if __name__ == "__main__":
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    errors = list(scan(root))
    for file, line, name in errors:
        print(f"{file}:{line}: {name}", file=sys.stderr)
    if not errors:
        print("Ability boundary: the module owns the ability proofs")
    sys.exit(bool(errors))
