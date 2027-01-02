"""Python imports this by itself at startup, because it's called sitecustomize.py and its folder is
in PYTHONPATH. It notes which of the edited lines have code and which of those run. It also opens a
copy in place of the project's SQLite file and tells which statements that gets."""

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


def follow(edited, note):
    files = {os.path.abspath(os.path.join(edited["root"], name)): name for name in edited["files"]}
    files = {os.path.normcase(path): name for path, name in files.items()}
    loaded = {}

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


class Statements:
    """Tells the check which statements a connection runs. Each one waits for the answer, or it could
    get there after the app has answered the request."""

    # Some apps open the file for every request, and Windows runs out of sockets if each time gets a
    # new one.
    free = []
    # Python closes a socket that it collects together with its connection, and then the next one
    # would get a closed one from `free`.
    sockets = []

    def __init__(self, port):
        import socket

        try:
            self.socket = self.free.pop()
        except IndexError:
            self.socket = socket.create_connection(("127.0.0.1", port))
            self.socket.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            self.sockets.append(self.socket)
        # The connection before could have left a transaction open.
        self("")

    def __call__(self, sql):
        text = sql.encode(errors="replace")
        # The length counts its own four bytes, as in the messages of Postgres.
        self.socket.sendall((len(text) + 4).to_bytes(4, "big") + text)
        self.socket.recv(1)

    def __del__(self):
        self.free.append(self.socket)


def use_copy(database, note):
    import sqlite3
    from urllib.parse import quote, unquote

    def plain(path):
        return os.path.normcase(os.path.realpath(path))

    copy, port = database["copy"], database["port"]
    own = {plain(path) for path in database["originals"]}
    connect = sqlite3.connect

    def connect_to_copy(database, *args, **options):
        path, query = os.fsdecode(database), None
        # Such as `file:///C:/app/db.sqlite3?mode=ro`.
        if options.get("uri") and path.startswith("file:"):
            path, _, query = path[5:].partition("?")
            path = unquote(path[2:] if path.startswith("//") else path)
            if os.name == "nt" and path[2:3] == ":":
                path = path[1:]
        # The app can have the path of the copy from `{db_file}` too.
        if plain(path) not in own | {plain(copy)}:
            return connect(database, *args, **options)
        note("opened")
        database = copy
        if query is not None:
            path = quote(copy.replace(os.sep, "/").lstrip("/"), safe="/:")
            database = f"file:///{path}?{query}"
        connection = connect(database, *args, **options)
        connection.set_trace_callback(Statements(port))
        return connection

    sqlite3.connect = sqlite3.dbapi2.connect = connect_to_copy
    if hasattr(os, "fork"):
        # Two processes can't share one.
        os.register_at_fork(after_in_child=Statements.free.clear)
    note("copy")


def main(folder):
    with open(os.path.join(folder, "input.json"), encoding="utf-8") as file:
        given = json.load(file)
    # The app is stopped without a chance to write anything at the end.
    notes = open(os.path.join(folder, "notes"), "a", encoding="utf-8", buffering=1)

    def note(what, name="", line=0):
        notes.write(f"{what}\t{line}\t{name}\n")

    import backend_checker_hold  # noqa: F401

    if given["database"]:
        use_copy(given["database"], note)
    if given["files"] and sys.version_info >= (3, 12):
        follow(given, note)


main(os.path.dirname(os.path.abspath(__file__)))
