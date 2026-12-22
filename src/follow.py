"""Python imports this by itself at startup, because it's called sitecustomize.py and its folder is
in PYTHONPATH. It notes which of the edited lines have code and which of those run."""

import ast
import json
import os
import sys


def lines_with_code(code):
    lines = {line for _, _, line in code.co_lines() if line}
    inside = [part for part in code.co_consts if hasattr(part, "co_lines")]
    return lines.union(*map(lines_with_code, inside))


def places(source, path, edited):
    """The line to look out for, for each edited line. Most stand for themselves. In the middle of
    a long text there's no code, so that's the first line of the statement. Decorators and the line
    with `def` run at startup, so for those it's the first line inside."""
    texts = source.splitlines()
    comments = {n for n, text in enumerate(texts, 1) if text.lstrip().startswith(b"#")}
    code = lines_with_code(compile(source, path, "exec", dont_inherit=True))
    found = {line: line for line in code.intersection(edited)}
    for part in ast.walk(ast.parse(source)):
        if isinstance(part, (ast.FunctionDef, ast.AsyncFunctionDef)):
            start = min(line.lineno for line in [part, *part.decorator_list])
            body = part.body[0].lineno
            first = min(code.intersection(range(body, part.end_lineno + 1)), default=None)
            for line in edited:
                if first and start <= line < body and line not in comments:
                    found[line] = first
        elif isinstance(part, ast.stmt) and not hasattr(part, "body"):
            inside = range(part.lineno, part.end_lineno + 1)
            first = min(code.intersection(inside), default=None)
            for line in edited:
                if first and line in inside and line not in comments:
                    found.setdefault(line, first)
    return found


def follow(folder):
    with open(os.path.join(folder, "edited.json"), encoding="utf-8") as file:
        edited = json.load(file)
    files = {os.path.abspath(os.path.join(edited["root"], name)): name for name in edited["files"]}
    files = {os.path.normcase(path): name for path, name in files.items()}
    # The app is stopped without a chance to write anything at the end.
    notes = open(os.path.join(folder, "notes"), "a", encoding="utf-8", buffering=1)
    loaded = {}

    def note(what, name="", line=0):
        notes.write(f"{what}\t{line}\t{name}\n")

    def on_line(code, line):
        name = files.get(os.path.normcase(code.co_filename))
        if name:
            if name not in loaded:
                note("loaded", name)
                with open(code.co_filename, "rb") as file:
                    loaded[name] = places(file.read(), code.co_filename, edited["files"][name])
                for other in loaded[name]:
                    note("code", name, other)
            for other, place in loaded[name].items():
                if place == line:
                    note("ran", name, other)
        # Once per line is enough, and it keeps the app fast.
        return sys.monitoring.DISABLE

    note("started")
    # The lower numbers are for debuggers, coverage and profilers.
    sys.monitoring.use_tool_id(3, "backend-checker")
    sys.monitoring.register_callback(3, sys.monitoring.events.LINE, on_line)
    sys.monitoring.set_events(3, sys.monitoring.events.LINE)


if sys.version_info >= (3, 12):
    follow(os.path.dirname(os.path.abspath(__file__)))
