# Settings

Everything is in `backend-checker.toml`, or the file given with `--config`. A key that isn't listed here is an error.

## `[app]`

| Key | Meaning |
| --- | --- |
| `start` | Command that starts the backend. Runs in `cmd` on Windows and `sh` elsewhere |
| `ready` | Path that answers with a 2xx status once the app is up |
| `build` | Command to run before starting. Optional |
| `folder` | Folder the commands run in, relative to the settings file |
| `share` | Files and folders that aren't in Git but are needed to run, such as `node_modules`, `.venv` or `.env`. Relative to `folder` |
| `env` | Environment variables for the app, on top of the ones you already have set |
| `openapi` | Path where the app serves its OpenAPI description as JSON |
| `ready_seconds` | How long to wait for `ready`. 60 by default |

`start` and `env` can contain `{port}`, `{db_port}` and `{db_name}`. The app has to listen on `{port}`.

In `cmd` a program path needs backslashes: `start = '.venv\Scripts\python.exe -m uvicorn app.main:app --port {port}'`. The single quotes keep TOML from reading them as escapes.

The last commit is checked out in `.git/backend-checker`. Folders in `share` are linked into it, so both versions use the same ones. That's fine for dependencies, but not for build output.

## `[database]`

| Key | Meaning |
| --- | --- |
| `url` | The PostgreSQL database to copy, such as `postgresql://app:app@127.0.0.1:5432/app_check` |

The user in `url` has to be allowed to create databases, and there has to be a database called `postgres` on the server. Each version's copy is dropped after the run. The server has to be on this machine.

The app has to connect with `{db_port}`, which goes through the proxy. Encryption has to be off or optional. If the driver insists on it, add `sslmode=disable` to its URL.

`idle_seconds` goes at the top of the file, above `[app]`. It's how long to watch the app before the first request, to learn what it sends on its own. 5 by default.

## `[users]`

```toml
[users]
ria = { headers = { Authorization = "Bearer {ria_token}" } }
admin = { headers = { Authorization = "Bearer {admin_token}" } }
```

A request with `as = "ria"` gets the headers listed there, plus any cookies from earlier answers to `ria`. A login that only uses cookies needs no header: `ria = { headers = {} }`.

## `[[request]]`

Requests are sent in the order they're written.

| Key | Meaning |
| --- | --- |
| `send` | Method and path, such as `GET /notes/{note}` |
| `as` | A name from `[users]` |
| `body` | JSON to send. A string is sent as it is, for JSON that TOML can't write, such as `'{"title": null}'` |
| `form` | Form fields to send instead of `body` |
| `headers` | Extra headers |
| `save` | Values to keep from the JSON answer. `save = { note = "items.0.id" }` keeps the `id` of the first item as `{note}` |
| `repeat` | How often to send it. Sending a write twice shows what happens to duplicates |

A saved `{name}` works in `send`, `body`, `form` and headers. If the old version's answer doesn't contain a value to save, the run stops, since the settings don't fit the app.

Good requests to have: every endpoint as every kind of user, someone else's data, an update that leaves some fields out, a list with a limit, and a search for part of a word.
