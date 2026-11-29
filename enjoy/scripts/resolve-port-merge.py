#!/usr/bin/env python3
"""Resolve the merge conflicts that every parallel port unit causes in the shared
registries of the Tauri crate, so a merge only stops for real conflicts.

Run from the repo root during a conflicted `git merge` (diff3 conflict style):
    python3 enjoy/scripts/resolve-port-merge.py
Files it does not know, and hunks it cannot classify, are left for a person.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HUNK = re.compile(r"<<<<<<< [^\n]*\n(.*?)\|\|\|\|\|\|\| [^\n]*\n(.*?)=======\n(.*?)>>>>>>> [^\n]*\n", re.S)


def unique_lines(ours: str, theirs: str) -> str:
    seen, out = set(), []
    for line in (ours + theirs).splitlines(True):
        if line.strip() and line in seen:
            continue
        seen.add(line)
        out.append(line)
    return "".join(out)


def modules(text: str) -> str:
    lines = text.splitlines()
    head = [line for line in lines if not line.startswith("pub mod ")]
    mods = sorted(set(line for line in lines if line.startswith("pub mod ")))
    return "\n".join(head).rstrip() + "\n\n" + "\n".join(mods) + "\n"


def dispatch(ours: str, base: str, theirs: str) -> str:
    # dispatch_backend lists one module per line inside `route!(...)`: union the lines.
    if "if let Some" not in ours + theirs:
        return unique_lines(ours, theirs)
    return legacy_dispatch(ours, base, theirs)


def legacy_dispatch(ours: str, _base: str, theirs: str) -> str:
    block = lambda name: f"    if let Some(result) = commands::{name}::handle(backend, channel, args).await {{\n        return Some(result);\n    }}\n"
    # rustfmt wraps long if-let lines, so match the handler calls themselves.
    names = list(dict.fromkeys(re.findall(r"commands::(\w+)::handle\(\s*backend,", theirs)))
    added = "".join(block(name) for name in names if not re.search(rf"commands::{name}::handle\(", ours))
    if "    None\n" in ours:
        return ours.replace("    None\n", added + "    None\n")
    tail = re.search(r"    commands::(\w+)::handle\(backend, channel, args\)\.await\n", ours)
    if tail:
        return ours.replace(tail.group(0), block(tail.group(1)) + added + "    None\n")
    return ours + added


def replayed(ours: str, _base: str, theirs: str) -> str:
    names = []
    for name in re.findall(r'"([A-Za-z]+)"', ours + theirs):
        if name not in names:
            names.append(name)
    return "".join(f'    "{name}",\n' for name in names)


def resolve(path: Path, hunk) -> bool:
    text = path.read_text()
    if "<<<<<<< " not in text and path.name != "Cargo.toml":
        return True
    text = HUNK.sub(lambda m: hunk(m.group(1), m.group(2), m.group(3)), text)
    if path.name == "mod.rs":
        text = modules(text)
    if path.name == "Cargo.toml":
        text = dedupe_dependency_tables(text)
    path.write_text(text)
    return "<<<<<<< " not in text


def dependencies(ours: str, _base: str, theirs: str) -> str:
    """Dependency lines by crate name; the same crate on both sides keeps one line with both feature lists."""
    entries: dict[str, str] = {}
    for line in (ours + theirs).splitlines():
        if not line.strip():
            continue
        name = line.split("=", 1)[0].strip()
        if name in entries and entries[name] != line:
            features = []
            for source in (entries[name], line):
                match = re.search(r"features = \[([^\]]*)\]", source)
                for feature in re.findall(r'"([^"]+)"', match.group(1) if match else ""):
                    if feature not in features:
                        features.append(feature)
            joined = ", ".join(f'"{feature}"' for feature in features)
            line = re.sub(r"features = \[[^\]]*\]", f"features = [{joined}]", entries[name])
        entries[name] = line
    return "".join(f"{line}\n" for line in entries.values())


def dedupe_dependency_tables(text: str) -> str:
    """A merge can also leave the same crate twice outside any hunk; fold those too."""
    out, table = [], []
    def flush():
        if table:
            out.extend(dependencies("\n".join(table) + "\n", "", "").splitlines())
            table.clear()
    for line in text.splitlines():
        if line.startswith("["):
            flush()
            out.append(line)
        elif re.match(r"^[A-Za-z0-9_-]+ = ", line):
            table.append(line)
        else:
            flush()
            out.append(line)
    flush()
    return "\n".join(out) + "\n"


RULES = {
    "src-tauri/Cargo.toml": dependencies,
    "src-tauri/src/commands/mod.rs": lambda o, b, t: o + t,
    "src-tauri/src/ipc.rs": dispatch,
}

ok = True
for relative, hunk in RULES.items():
    ok &= resolve(ROOT / relative, hunk)
replay = ROOT / "src-tauri/src/replay.rs"
text = replay.read_text()
if "<<<<<<< " in text:
    text = HUNK.sub(lambda m: replayed(m.group(1), m.group(2), m.group(3)) if "const REPLAYED" in m.group(2) or '",\n' in m.group(1) else m.group(0), text)
    replay.write_text(text)
    ok &= "<<<<<<< " not in text
print("resolved" if ok else "conflicts remain: resolve them by hand")
sys.exit(0 if ok else 1)
