"""Python imports this by itself at startup, because it's called sitecustomize.py and its folder is
in PYTHONPATH. It notes which of the edited lines have code and which of those run."""

import json
import os
import sys


def lines_with_code(code):
    lines = {line for _, _, line in code.co_lines() if line}
    inside = [part for part in code.co_consts if hasattr(part, "co_lines")]
    return lines.union(*map(lines_with_code, inside))


def follow(folder):
    with open(os.path.join(folder, "edited.json"), encoding="utf-8") as file:
        edited = json.load(file)
    files = {os.path.abspath(os.path.join(edited["root"], name)): name for name in edited["files"]}
    files = {os.path.normcase(path): name for path, name in files.items()}
    # The app is stopped without a chance to write anything at the end.
    notes = open(os.path.join(folder, "notes"), "a", encoding="utf-8", buffering=1)
    loaded = set()

    def note(what, name="", line=0):
        notes.write(f"{what}\t{line}\t{name}\n")

    def on_line(code, line):
        name = files.get(os.path.normcase(code.co_filename))
        if name:
            lines = edited["files"][name]
            if name not in loaded:
                loaded.add(name)
                note("loaded", name)
                with open(code.co_filename, "rb") as file:
                    module = compile(file.read(), code.co_filename, "exec", dont_inherit=True)
                for other in lines_with_code(module).intersection(lines):
                    note("code", name, other)
            if line in lines:
                note("ran", name, line)
        # Once per line is enough, and it keeps the app fast.
        return sys.monitoring.DISABLE

    note("started")
    # The lower numbers are for debuggers, coverage and profilers.
    sys.monitoring.use_tool_id(3, "backend-checker")
    sys.monitoring.register_callback(3, sys.monitoring.events.LINE, on_line)
    sys.monitoring.set_events(3, sys.monitoring.events.LINE)


if sys.version_info >= (3, 12):
    follow(os.path.dirname(os.path.abspath(__file__)))
