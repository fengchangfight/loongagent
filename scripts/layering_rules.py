#!/usr/bin/env python3
"""Dependency-direction rules for the loongagent workspace (ADR-0004).

Allowed internal edges. Anything not listed is a violation, and a crate that
depends on something *above* it in the stack is the violation we care about most:
the kernel must never depend on the server, the schema must never depend on
anything, and a client must never reach back into the kernel.

With stdin it validates cargo metadata (what scripts/check-layering.sh pipes in).
With --emit-map it prints docs/crate-map.md instead, so the human-readable map is
a product of these same rules rather than a copy of them that can rot.
"""
import argparse
import json
import os
import sys

ALLOWED = {
    # the protocol's single source of truth depends on nothing of ours
    "loong-schema": set(),
    # the signed envelope, shared by the local agent and the control plane
    # (ADR-0012 §1: the two deploy independently, so this code cannot be copied)
    "loong-pack": set(),
    # pack distribution: reads the envelope, speaks HTTP to the control plane
    "loong-control": {"loong-pack", "loong-http", "loong-config"},
    # edges (pluggable, language-neutral, no kernel knowledge)
    "loong-protocol": {"loong-schema"},
    "loong-eventlog": {"loong-schema"},
    "loong-http": set(),
    "loong-proc": set(),
    "loong-manifest": set(),
    "loong-providers": {"loong-schema", "loong-http"},
    "loong-sandbox": {"loong-schema"},
    "loong-tools": {"loong-schema", "loong-proc", "loong-http"},
    "loong-hooks": {"loong-schema", "loong-http", "loong-proc", "loong-manifest"},
    "loong-mcp": {"loong-schema", "loong-protocol", "loong-http", "loong-tools", "loong-manifest"},
    "loong-skills": {"loong-schema", "loong-tools"},
    # a roster declaration is a document, not a setting: it parses and validates on
    # its own so that a format error is caught before any agent exists (ADR-0025)
    "loong-roster": set(),
    "loong-config": {"loong-schema"},
    # plugins are content bundles: they install a repository's skills and read the
    # paths configuration defines, but know nothing about the kernel (ADR-0018)
    "loong-plugin": {"loong-config", "loong-skills"},
    # the derived index reads the log; it is disposable and rebuildable
    "loong-index": {"loong-schema", "loong-eventlog"},
    # the layered context memory is derived from the log too, and is equally
    # disposable; it must never learn about the kernel (ADR-0017)
    "loong-context": {"loong-schema", "loong-eventlog", "loong-http"},
    # the fixed kernel calls its edges through traits; it never knows adapters
    "loong-kernel": {"loong-schema", "loong-eventlog", "loong-index", "loong-context", "loong-providers", "loong-sandbox", "loong-tools", "loong-hooks", "loong-mcp", "loong-skills", "loong-roster", "loong-config"},
    # surfaces
    "loong-server": {"loong-schema", "loong-protocol", "loong-eventlog", "loong-kernel"},
    "loong-tui": {"loong-schema", "loong-protocol"},
    "loong-tui-app": {"loong-schema", "loong-tui"},
    # the web portal — needs the client's root ($LOONGAGENT_HOME) to read the session catalogue,
    # and the schema so the page renders the protocol's own event kinds (design/web-surface.md §4)
    "loong-web": {"loong-config", "loong-schema"},
    # the lightweight markdown knowledge base — a standalone surface over a directory
    # of notes; it reads provider config and speaks to models, but knows nothing of
    # the kernel or the session protocol (docs/superpowers/specs/2026-11-28-knowledge-base-design.md)
    "loong-kb": {"loong-config", "loong-providers"},
    # the debate-driven document-enhancement surface (docs/design/challenge.md):
    # like kb it serves one page on its own port, but it drives the kernel's
    # spawn/collect loop, so it reaches the kernel and the roster as well.
    "loong-challenge": {"loong-config", "loong-providers", "loong-roster", "loong-kernel", "loong-schema"},
    # the study surface mounted inside the web portal (docs/design/reverse.md §4):
    # it depends on the portal it is mounted in, never on the kernel directly.
    "loong-reverse-ui": {"loong-web"},
    # the reverse-engineering surface vendored from Craft Anything
    # (docs/design/reverse.md): a layer below the kernel, which reaches it through
    # the `loong-mcp` edge, never the other way round.
    "loong-reverse-evidence": set(),
    "loong-reverse-platform": {"loong-reverse-evidence"},
    "loong-reverse-formats": set(),
    "loong-reverse-disasm": {"loong-reverse-formats"},
    "loong-reverse-js": set(),
    "loong-reverse-analysis": {"loong-reverse-evidence", "loong-reverse-formats", "loong-reverse-disasm", "loong-reverse-js"},
    "loong-reverse-engine": {"loong-reverse-evidence", "loong-reverse-platform", "loong-reverse-formats", "loong-reverse-disasm", "loong-reverse-js", "loong-reverse-analysis"},
    "loong-reverse-mcp": {"loong-reverse-evidence", "loong-reverse-engine", "loong-reverse-platform"},
    "loong-reverse-testkit": set(),
    # the loongagent-owned stdio binary over the vendored library (docs/design/reverse.md §3)
    "loong-reverse-mcp-bin": {"loong-reverse-evidence", "loong-reverse-engine", "loong-reverse-platform", "loong-reverse-mcp"},
    # the one binary that ties faces together
    "loongagent": {
        "loong-schema", "loong-protocol", "loong-eventlog", "loong-http", "loong-proc", "loong-manifest", "loong-providers",
        "loong-sandbox", "loong-tools", "loong-hooks", "loong-mcp", "loong-skills", "loong-plugin", "loong-config", "loong-index", "loong-context", "loong-kernel", "loong-server", "loong-tui", "loong-tui-app", "loong-web", "loong-kb", "loong-challenge", "loong-reverse-ui", "loong-control", "loong-pack", "loong-roster",
    },
}


# The package whose crate directory is not its own name minus the `loong-` prefix.
# Every other package follows the mechanical rule.
DIRECTORY_EXCEPTIONS = {"loongagent": "cli"}
# The vendored reverse crates sit one level deeper (docs/design/reverse.md).
for _name in ("evidence", "platform", "formats", "disasm", "js", "analysis", "engine", "mcp", "testkit"):
    DIRECTORY_EXCEPTIONS[f"loong-reverse-{_name}"] = f"reverse/vendor/loong-reverse-{_name}"
# The loongagent-owned server binary lives beside the vendor copy, not under it.
DIRECTORY_EXCEPTIONS["loong-reverse-mcp-bin"] = "reverse/mcp-server"
# The study surface for the web portal lives beside it, under crates/reverse/ui.
DIRECTORY_EXCEPTIONS["loong-reverse-ui"] = "reverse/ui"


def crate_directory(name: str) -> str:
    """The directory under crates/ that holds this package."""
    if name in DIRECTORY_EXCEPTIONS:
        return DIRECTORY_EXCEPTIONS[name]
    if not name.startswith("loong-"):
        raise SystemExit(
            f"layering_rules.py: {name}: no loong- prefix and no directory in "
            "DIRECTORY_EXCEPTIONS, so its header cannot be found"
        )
    return name[len("loong-") :]


def header_line(root: str, name: str) -> str:
    """The first line of the crate's `//!` module header, marker removed.

    The header is the narrative the hand-written crate table used to carry, so a
    crate without one is a hard failure: an empty cell would silently drop it.
    """
    # The CLI and the loongagent-owned reverse server binary open with src/main.rs;
    # every other package (including the vendored ones, whose directory is
    # exceptional) opens with src/lib.rs.
    source = "main.rs" if name in ("loongagent", "loong-reverse-mcp-bin") else "lib.rs"
    path = os.path.join(root, "crates", crate_directory(name), "src", source)
    try:
        with open(path, encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("//!"):
                    text = line[3:].strip()
                    if text:
                        # A module contract opens with `Purpose:`; the map
                        # carries the sentence, not the field label.
                        for label in ("Purpose:", "**Purpose:**"):
                            if text.startswith(label):
                                text = text[len(label) :].strip()
                                break
                        if text:
                            return text
                    break
    except OSError as error:
        raise SystemExit(
            f"layering_rules.py: {name}: cannot read {path}: {error.strerror or error}"
        )
    raise SystemExit(
        f"layering_rules.py: {name}: {path} has no //! header line, so the crate "
        "map would carry a blank cell"
    )


def emit_map(root: str) -> int:
    """Print docs/crate-map.md to stdout: one line per crate, byte-stable.

    Sorted by crate name and by edge, written as UTF-8 bytes, ending in exactly
    one newline, so check-docs.py can regenerate and compare it verbatim.
    """
    lines = [
        "# Crate map",
        "",
        "Generated from the `ALLOWED` edges in `scripts/layering_rules.py`, which",
        "`scripts/check-layering.sh` enforces in CI. Regenerate it with:",
        "",
        "```",
        "python3 scripts/layering_rules.py --emit-map . > docs/crate-map.md",
        "```",
        "",
        "Dependencies may only point **down**: the schema depends on nothing, the",
        "kernel never depends on a surface, and a client never reaches back into the",
        "kernel. The edges below are every internal dependency allowed; anything not",
        "listed is a violation. The middle column is each crate's own `//!` header.",
        "",
        "| Crate | What it is | Allowed dependencies |",
        "|---|---|---|",
    ]
    for name in sorted(ALLOWED):
        edges = ALLOWED[name]
        allowed = ", ".join(f"`{edge}`" for edge in sorted(edges)) if edges else "—"
        lines.append(f"| `{name}` | {header_line(root, name)} | {allowed} |")
    lines.append("")
    sys.stdout.buffer.write("\n".join(lines).encode("utf-8"))
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        prog="layering_rules.py",
        description="Check the crate dependency direction (reads cargo metadata on stdin), "
        "or emit the generated crate map.",
    )
    parser.add_argument(
        "--emit-map",
        metavar="ROOT",
        default=None,
        help="print docs/crate-map.md for the workspace rooted at ROOT, instead of "
        "reading metadata on stdin",
    )
    args = parser.parse_args()
    if args.emit_map is not None:
        return emit_map(args.emit_map)

    meta = json.load(sys.stdin)
    members = {p["name"]: p for p in meta["packages"]}
    problems = []
    for name, pkg in sorted(members.items()):
        if name not in ALLOWED:
            problems.append(f"{name}: not classified in scripts/layering_rules.py")
            continue
        # Only normal dependencies are governed: a dev-dependency is a test
        # affordance (a kernel test may reach for a scripted model), not part of
        # the shipped dependency direction.
        internal = {
            d["name"]
            for d in pkg.get("dependencies", [])
            if d["name"] in members and d.get("kind") in (None, "normal")
        }
        extra = internal - ALLOWED[name]
        for dep in sorted(extra):
            problems.append(
                f"{name} -> {dep}: not allowed (see scripts/layering_rules.py)"
            )
    if problems:
        print("layering check FAILED:", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        return 1
    print(f"layering check OK ({len(members)} crates, edges point down only)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
