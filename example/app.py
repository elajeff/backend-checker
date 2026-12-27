import os

import psycopg2
from flask import Flask, jsonify, request

app = Flask(__name__)
db = psycopg2.connect(os.environ["DATABASE_URL"])
db.autocommit = True


def rows(sql, *values):
    with db.cursor() as cursor:
        cursor.execute(sql, values)
        return [dict(zip([c.name for c in cursor.description], row)) for row in cursor]


@app.get("/")
def home():
    return "ok"


@app.get("/notes")
def notes():
    return jsonify(rows("SELECT id, title FROM notes WHERE owner = %s ORDER BY id", request.headers["X-User"]))


@app.get("/notes/<int:note>")
def note(note):
    found = rows("SELECT id, title FROM notes WHERE id = %s AND owner = %s", note, request.headers["X-User"])
    return (jsonify(found[0]), 200) if found else ("", 404)
# nothing
import nothing_like_this
