# Settings

Everything is in `backend-checker.toml`, or the file given with `--config`. A key that isn't listed here is an error.

`backend-checker init` writes the first version of it.

- The commands come from `pom.xml`, `build.gradle`, `package.json`, or the Python file with the app in it.
- In a Node app the port goes into `PORT`, or into a name such as `APP_PORT` if `.env` has that instead.
- The database comes from a PostgreSQL, MySQL or MariaDB address in `.env`, from variables such as `DB_HOST` and `DB_PORT`, or from Spring's `application` files. If there's none, it's the first SQLite file in the project, and variables in `.env` that name it get `{db_file}`.
- With several addresses in `.env` it takes `DATABASE_URL`, or else the first by name. The others go to the same copy if they have the same database name. `init` prints the ones that don't, since the app would still use the real database there.
- Redis comes from an address in `.env`, from variables such as `REDIS_HOST`, or from Spring's `application` files. If nothing runs there, it's left out. If it's on another machine, the versions use one on this machine.
- Folders and files such as `node_modules`, `.venv` and `.env` go into `share` if they aren't in Git.
- Packages that send or change something elsewhere, such as Stripe, Nodemailer or Supabase, are named, since a check [holds that back](#calls-to-other-services) and the app gets an empty answer. It only knows common packages.

If the app doesn't start, it says why and leaves the file for you to correct. A folder that's built by another project and isn't in Git is a common reason, and it belongs in `share`.

## `[app]`

| Key | Meaning |
| --- | --- |
| `start` | Command that starts the backend. Runs in `cmd` on Windows and `sh` elsewhere. It shouldn't build the app, since the old version is started twice in the same folder |
| `ready` | Path that answers with a 2xx status once the app is up. Without it, any answer to `/` below 500 counts |
| `build` | Command to run before starting. Optional |
| `folder` | Folder the commands run in, relative to the settings file |
| `share` | Files and folders that aren't in Git but are needed to run, such as `node_modules`, `.venv` or `.env`. Relative to `folder` |
| `watch` | Automatic checks only run after an edit to one of these files or folders, such as `["src/main", "pom.xml"]`. Relative to `folder`. Without it, any edit counts. `find` uses it too |
| `env` | Environment variables for the app, on top of the ones you already have set. The build gets them too, except the ones with a `{...}` value from below |
| `save_answers` | Hosts of [other services](#calls-to-other-services) that are really asked, but only once, such as `["api.openai.com"]` |
| `let_through` | Hosts of other services that really get everything the app sends them, such as `["login.example.com"]`. A name counts for its subdomains too |
| `openapi` | Path where the app serves its OpenAPI description as JSON |
| `ready_seconds` | How long to wait for `ready`. 60 by default |
| `change_data` | `true` lets a check change a database that isn't copied. Without it, a check stops if `.env` or the settings of Spring or Django name one, such as MongoDB |
| `answer_seconds` | How long to wait for each answer. After three requests without one, the rest aren't sent. 30 by default |

`start` and `env` can contain `{port}`, and `{db_port}` and `{db_name}` for PostgreSQL and MySQL or `{db_file}` for SQLite, and `{redis_port}` for [Redis](#redis). The app has to listen on `{port}`.

In `cmd` a program path needs backslashes: `start = '.venv\Scripts\python.exe -m uvicorn app.main:app --port {port}'`. The single quotes keep TOML from reading them as escapes.

The last commit is checked out in `.git/backend-checker`. Folders in `share` are linked into it, so both versions use the same ones. That's fine for dependencies, but not for build output.

Next.js refuses links that lead out of its root folder, so the build gets the folder that contains both. If `next.config` sets `outputFileTracingRoot` or `turbopack.root` itself, that one is used and the build can fail.

Every Next.js build gives other names and numbers to its files, scripts and forms. Pages are compared without them, so a value that a page only hands to a client component isn't compared.

A version that's still built from the last check isn't built again. It is if the `build` command or something in `share` has changed.

### Windows, Linux and macOS

Commands and paths can be different on your machine and on GitHub or a teammate's. `[app.windows]`, `[app.linux]` and `[app.macos]` replace `share`, `build` and `start` there, and add to `env`:

```toml
[app]
share = [".venv", ".env"]
start = '.venv\Scripts\python.exe -m flask run --port {port}'

[app.linux]
share = []
start = "python -m flask run --port {port}"
```

What isn't in there stays the same.

### If an edit doesn't show

Once the file is complete, change something a request returns and run a check. If it says 0 changed, the edit doesn't get into the build, such as when a build tool takes the old output from a cache. Nx did that, so a check turns its cache off.

## `[database]`

| Key | Meaning |
| --- | --- |
| `url` | The PostgreSQL, MySQL or MariaDB database to copy, such as `postgresql://app:app@127.0.0.1:5432/app` or `mysql://root:root@127.0.0.1:3306/app` |
| `copy_to` | The server for the copies, if `url` is on another machine, such as `postgresql://postgres:postgres@127.0.0.1:55432` |
| `file` | The SQLite file to copy instead, such as `db.sqlite3`. Relative to `folder` |

### PostgreSQL

The user in `url` has to be allowed to create databases, and there has to be a database called `postgres` on the server. The copies are dropped after the run. If something is connected to the database, `pg_dump` and `psql` have to be on your `PATH`, unless PostgreSQL runs in Docker.

The app has to connect with `{db_port}`, which goes through the proxy. Encryption has to be off or optional. If the driver insists on it, add `sslmode=disable` to its URL.

### PostgreSQL on another machine

Nothing is ever created next to a database that runs somewhere else, such as on Supabase, Neon or RDS. `pg_dump` reads it, and the copies go to a server on this machine:

```toml
[app.env]
DATABASE_URL = "postgresql://postgres:postgres@127.0.0.1:{db_port}/{db_name}"

[database]
url = "postgresql://app:secret@db.example.com:5432/app"
copy_to = "postgresql://postgres:postgres@127.0.0.1:55432"
```

```sh
docker run -d -e POSTGRES_PASSWORD=postgres -p 127.0.0.1:55432:5432 postgres:18
```

It has to be at least as new as the original and needs the same extensions. The app signs in to the copy with the login of `copy_to`. If the owners of the original don't exist there, everything in the copy belongs to that login. The whole database is read before every check, so use one with test data.

`init` writes this if the address in `.env` isn't on this machine.

### Supabase

An online Supabase database only fits into Supabase's own server, because of its logins and extensions. `supabase start` runs one, and then this is the place for the copies:

```toml
copy_to = "postgresql://supabase_admin:postgres@127.0.0.1:54322"
```

If you develop against the local one anyway, use `supabase_admin` instead of `postgres` in `url`, with the same password. `postgres` isn't allowed to copy everything. The app can keep signing in as `postgres`, so its row level security works as usual.

For the online one use the direct connection or the session pooler on port 5432. The direct one only has an IPv6 address, which Docker often can't reach.

### MySQL and MariaDB

MySQL can't copy a database by itself. So `mysqldump` reads it once, and every version gets it written into a new one. The tools come from the server's container, or from your `PATH` if it doesn't run in Docker. The original is only read, and the copies are dropped after the run.

That's slow on a disk, because MySQL saves each table on its own. Copying 30 small tables took 3 to 7 seconds on mine, and 0.5 in memory. A second server that keeps everything in memory does that:

```sh
docker run -d --tmpfs /var/lib/mysql -e MYSQL_ROOT_PASSWORD=root -p 127.0.0.1:53306:3306 mysql:8.4
```

```toml
[app.env]
DATABASE_URL = "mysql://root:root@127.0.0.1:{db_port}/{db_name}"

[database]
url = "mysql://app:secret@127.0.0.1:3306/app"
copy_to = "mysql://root:root@127.0.0.1:53306"
```

- Use the same version as your own server, or `mariadb` with `MARIADB_ROOT_PASSWORD`.
- The app signs in to the copy with the login of `copy_to`. Without `copy_to` it's the one in `url`, and that one has to be allowed to create databases. The user in many Compose files only has rights for its own database.
- Connect with `127.0.0.1`. Many drivers take `localhost` for a socket on Linux and macOS and ignore the port, and then the check says that the app never connected.
- Encryption has to be off or optional.
- If the app names the original database, as in `SELECT id FROM app.users`, that query gets an error in the check, or it would change the original. Leave the name out.
- Triggers, views and procedures in the copy belong to the login that writes it.

It works the same way for a database on another machine. `init` writes `copy_to` if the address in `.env` isn't on this machine or its login isn't `root`.

### SQLite

A Python app opens the copy by itself, even if the path is written in its code. This works for everything that uses Python's own `sqlite3`, such as Django and SQLAlchemy. A small script in `PYTHONPATH` opens the copy whenever the app asks for the file, and tells the check which queries it gets.

Any other app has to read the path from a variable, and `[app.env]` sets it, such as `DATABASE_URL = "file:{db_file}"`. If an app does neither, the check stops before the first request. Its queries aren't compared, only the answers.

Your dev server can keep running. What it has written but not moved into the file yet, in `-wal` or `-journal`, is copied too.

### Before the first request

`idle_seconds` goes at the top of the file, above `[app]`. It's how long to watch the app before the first request, to learn what it sends on its own. 1 by default. Raise it if the app is still busy with its own work by then. After the last request, the app is watched for one more second, or for 5 if a query seems to have changed, since a scheduled job or a query that comes late can look like a change.

## `[redis]`

```toml
[app.env]
REDIS_URL = "redis://127.0.0.1:{redis_port}"

[redis]
url = "redis://localhost:6379"
```

Without this, all versions use the same Redis. Then the new version can answer with what the old one cached, and the change doesn't show. If a worker of yours is running, it also gets the jobs that a check puts in a queue.

`init` writes this. A check says so if it's missing, but only if it finds the address where `init` looks for it.

- Each version gets numbered databases that were empty, from the last one down. They're emptied again after the run, and your own aren't touched.
- `url` is a Redis or Valkey on this machine. Nothing is copied from it, so the versions start without your sessions and caches. If it needs a password, put it in both addresses.
- If the app reads a host and a port, `{redis_port}` goes into the variable for the port.
- `SELECT` works, and `FLUSHALL` only empties the database that the version is using.
- Messages sent with `PUBLISH` still reach every version, since Redis doesn't keep them apart by database.
- What the app writes is compared like the calls to other services, such as `options: "EX 3600" -> "EX 60" in Redis SET login:*`. What it only reads or takes out of a queue isn't listed.
- Jobs of BullMQ, Celery and RQ have their name and data, such as `job emails/welcome`. If a job of BullMQ or Celery fails while a check runs, that's listed with the reason. Other libraries show up as what they write, such as `Redis LPUSH queue:default`.
- That comes from Redis's `MONITOR`, so a user in `url` needs the right to run it.
- It doesn't work with Redis Cluster or Upstash.

## Calls to other services

A check sends every request at least three times. In Java, Node and Python, the app's emails and its calls to other computers on ports 80 and 443 go to backend checker instead, so nothing is paid or sent three times.

- `GET`, `HEAD` and `OPTIONS` go through to the service, since they only read.
- Everything else is held back. The app gets a 200 with `{}`, or with nothing if it neither sends nor asks for JSON or a form.
- Emails sent through a mail server (ports 25, 465, 587, 1025, 2465, 2525 and 2587) are taken and not sent, whatever the login. In Node and Python that includes a server on your own computer, such as Mailpit.
- All of them are compared like database queries. If an edit changes the amount of a payment or drops a call, it's in the report, with the field that's different.
- The calls that were held back are listed below the report, or with the error if the app doesn't start.

In an email, the subject, the sender, everyone it goes to and each line of the text are compared, and the name and size of the files. A line with a random link isn't, since it's different every time. The other lines still are.

If the app needs a real answer, such as from a language model, add the host to `save_answers`:

```toml
[app]
save_answers = ["api.openai.com"]
```

The service is asked once for everything the app sends to it, with your own key. The answer is kept in `.git/backend-checker/answers`, so it isn't in Git, and both versions get the same one in every check. What the app sends is compared too. If an edit changes the prompt, that's a new question, and the service is asked again. Ids and times in it don't count. Errors aren't kept. Delete the folder to ask for everything again.

With `let_through`, the calls to a host go through each time, at least three times in every check, and encrypted ones aren't compared. That's for a service whose answers can't be used twice, such as a login.

A certificate that's made for each check lets it read encrypted calls. Only the app in the check trusts it, through `NODE_EXTRA_CA_CERTS` in Node, the script from `PYTHONPATH` in Python, and a file named in `JAVA_TOOL_OPTIONS` in Java. HTTP/2 and WebSockets aren't supported, so an app that insists on one of them gets an error unless the host is in `let_through`.

These aren't held back:

- Calls on other ports than the ones above.
- Emails that go through a `sendmail` command.
- In Python, packages that connect with a C library, such as `pycurl` and `grpcio`, and sockets that `gevent` has replaced.
- In Java, clients built on Netty, such as Spring's `WebClient`. The JVM is told to use a proxy, and Netty doesn't look at that. Java's own clients, Apache HttpClient and Jakarta Mail do.

## Files

In Node and Python, the files that a request writes, moves or deletes are compared like the calls to other services. They're listed by folder and ending, such as `write uploads/*.png`, since the name is often another one every time. The name itself is compared too if it isn't random. In a text, every line is compared, and every field in JSON. For anything else, or texts of more than 100 kB, it's the size and a short number made from the content.

- Logs, databases, temporary files and what's in `node_modules`, `__pycache__`, `.next` or `.cache` are left out.
- Files written by a native library, such as Sharp, or by another program aren't seen.
- The files are really written, in the folder that the version runs in. If you run a check yourself, the new version runs in your project. In automatic checks, it's a copy.
- Uploads to a service such as S3 are [calls to it](#calls-to-other-services).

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
| `send` | Method and path, such as `GET /notes/{note}`. `WS /chat` opens [a WebSocket](#websockets) |
| `as` | A name from `[users]` |
| `body` | JSON to send. A string is sent as it is, for JSON that TOML can't write, such as `'{"title": null}'` |
| `form` | Form fields to send instead of `body` |
| `files` | Files to upload, by field, such as `files = { avatar = "tests/cat.png" }`. The path starts at the settings file. `form` has the fields that go with them |
| `headers` | Extra headers |
| `save` | Values to keep from the JSON answer. `save = { note = "items.0.id" }` keeps the `id` of the first item as `{note}` |
| `messages` | What to send over a WebSocket, one after the other |
| `status` | The status it gets if it's meant to fail, such as `404` for someone else's note |
| `repeat` | How often to send it. Sending a write twice shows what happens to duplicates |

A saved `{name}` works in `send`, `body`, `form`, `messages` and headers. If the old version's answer doesn't contain a value to save, the requests that use it are sent with a made-up one. The report says so, and the exit code is 2 if nothing else changed. If only the new version's answer doesn't contain it, those requests are listed at the end of the report without their changes.

## WebSockets

`WS` and a path opens a connection, and every message the app sends over it is compared.

```toml
[[request]]
send = "WS /chat"
as = "ola"

[[request]]
send = "POST /messages"
as = "ria"
body = { text = "hi" }

[[request]]
send = "WS /chat"
as = "ola"
messages = [{ type = "read" }, "a text"]
```

- A connection stays open until the app closes it or the check ends. A message belongs to the request that ran when it came. So if `POST /messages` doesn't reach Ola anymore, that request has `-1x message "chat" on WS /chat as ola`.
- A second request with the same `send` and `as` uses the open connection again. If the app has closed it, there's a new one.
- Messages in JSON are compared by field, and named after their `type`, `event` or `action`. Other texts are compared as a whole, and binary ones by size and content.
- If the app closes a connection, the code and the reason are compared too.
- After each message it waits half a second for the first answer, and then until nothing came for 0.1 seconds, at most 2 seconds. What comes later counts for the next request.
- Log in as in the app: with a cookie or a header of the user, a token in the path, or a first message. A browser can't set headers, so apps also use `Sec-WebSocket-Protocol` for it. `Origin` is the app's own address if you don't set another one.

### Socket.IO

For Socket.IO 3 or newer, the path ends in `/socket.io`. `body` is what the client passes as `auth`, and a message is a list with the name of the event and its values.

```toml
[[request]]
send = "WS /socket.io"
as = "ola"
body = { token = "{ola_token}" }
messages = [["join", "room 1"], ["typing"]]
```

If the app calls back after an event, that's compared as `answer to "join"`. Namespaces other than `/` aren't supported.

## Recording

`backend-checker record <port>` starts your current files on a copy of the database and listens on `<port>`. It sends the requests that are already in the settings first, so the new ones can build on them. Press Enter to stop. Ctrl+C throws the recording away.

- Every login gets a user, `user1` and so on. Rename them if you like, in `as` too.
- Everything is sent once more to a new copy. A value of 6 or more characters that's different the second time and is used by a later request becomes a `{name}`. Other values stay as they are.
- A request that gets another status the second time is listed. It often depends on something that isn't in the recording, such as a login from before.
- A request that got a status from 400 to 499 is recorded with that `status`, so it counts as meant to fail.
- CSS, scripts, images, fonts and `OPTIONS` requests aren't recorded, and a `GET` that got the same answer before isn't either, unless something was written in between. The same goes for pages that Next.js loads before anyone opens them.
- Next.js server actions aren't recorded, since their ids change with every build. If the login is one, sign in, copy the session cookie from the browser and put it in the settings: `ria = { headers = { Cookie = "session=..." } }`. When it expires, it needs a new one.
- Of the headers, only `Authorization` and the ones that start with `X-` are kept.

## Requests that already failed

If a request gets a status of 400 or more from both versions, or no answer, the code after that point didn't run. An edit there wouldn't show, so these are listed below the report.

- If it's meant to fail, set `status`. It's listed again if the old version gives another error.
- With `repeat`, `status` is for the ones that fail. A `DELETE` that's sent twice can have `status = 404` for the second one.
- Server errors come first, since the short list stops after ten.
- Requests that fail because an earlier answer had no value to save aren't listed. The report names that answer already.
- It doesn't change the exit code.

## Edited lines that didn't run

After the report comes a list of the edited lines that didn't run while the requests were sent. For now that works for Java, Python 3.12 and newer, and Node. Edited files in other languages, such as Go, Ruby or SQL, are listed as files where it can't tell. So is XML in `src/main`, where MyBatis keeps its queries.

- A line that ran while the app was starting counts as run.
- For a line that was only removed, it looks at whether the old version ran it. Those have `(removed)` behind them.
- A line in the middle of a long statement, such as the second line of an SQL text, counts as run if the statement ran. Decorators, annotations and the start of a method count as run if the method ran.
- In Node each statement and call counts on its own. If only some of them ran, the line has `(part of it)` behind its number, such as `if (id === 2) remove(id)` when the id was never 2.
- Comments and blank lines aren't listed. Neither are tests: files in a folder called `test`, `tests`, `__tests__` or `spec`, files named like `test_notes.py`, `notes_test.go`, `notes.test.ts` or `notes.spec.ts`, and `conftest.py`.
- With `watch` set, only those paths are looked at.
- A line that ran isn't always tested. `if count > 100:` runs with any count, but only 100 and 101 show whether it should have been `>=`.
- It doesn't change the exit code.
- What a rule on a Java field does, such as `@Size(max = 120)`, can't be told from the lines that ran, so it isn't listed.

The app needs no change for this. In Python, a small script is put in `PYTHONPATH`, and Python tells it once about every line that runs. Python doesn't read that variable if it's started with `-I` or `-E`, and then the files are listed as ones where it can't tell.

In Node, a small script is loaded with `--require` in `NODE_OPTIONS`. It uses Node's own debugger to put a breakpoint on each edited line that doesn't stop anything. If the code is built first, such as with `tsc` or esbuild, turn on source maps in the build (`"sourceMap": true`, `--sourcemap`). `init` does that if `tsc`, esbuild or tsup is the last command of the `build` script. Without them, or if the build is minified, the files are listed as ones where it can't tell. Next.js needs `next build --debug-prerender` for this, which `init` writes if your version has it. It's a build for finding mistakes, so if you run the check yourself, build again before you deploy `.next`.

It can't tell either if the start command sets `NODE_OPTIONS` itself, or for files the app never loads.

In Java, the JVM's debugger interface is turned on with `JAVA_TOOL_OPTIONS`, and each edited line gets a breakpoint that doesn't stop anything. It connects to backend checker on this machine and isn't open to others. The start command can't have a debugger of its own.

## Finding a commit

`backend-checker find <commit>` compares that commit with your current files. If something changed, it runs the version in the middle and goes on with each half that still has a change.

- With `watch` set, commits that don't touch those paths are left out.
- Merged branches count as one commit, the merge.
- A commit that doesn't build or start is skipped. If the change could be in it or in the next one, both are listed.
- A change that was undone later in the range can be missed.
- Every version gets a copy of the same database, so go back only as far as the old code still works with it.
- Build output stays in the checkout from one version to the next. If your build tool keeps files that are gone from the source, clean them in `build`.

## Automatic checks

`backend-checker auto on` adds a hook to the tools below if you have used them, and `auto off` removes it. Run `auto on` again after installing another tool or a new version of this one.

| Tool | File | Event |
| --- | --- | --- |
| Claude Code | `~/.claude/settings.json` | `Stop`, `UserPromptSubmit` |
| Codex | `~/.codex/hooks.json` | `Stop`, `UserPromptSubmit` |
| Antigravity | `~/.gemini/config/hooks.json` | `Stop` |
| Gemini CLI | `~/.gemini/settings.json` | `AfterAgent` |
| Grok Build (desktop) | `~/.cursor/hooks.json` | `stop` |
| Copilot | `~/.copilot/hooks/backend-checker.json` | `agentStop` |

The plugin brings its own hooks, for Claude Code, Codex and Antigravity. With it, checks are on unless `backend-checker.auto` is `false`. If you use both, the second one finds nothing new to check.

`CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `COPILOT_HOME` are used if they're set. Whether it's on is in Git's config as `backend-checker.auto`, so a project's own value goes before the global one.

Grok Build was called Cursor and still uses that folder. Its terminal version, `grok`, ignores what a hook prints after an answer, so the AI there wouldn't hear about a change.

- Each check compares with the files at the last automatic check, so an edit is reported once, even if it's committed right away. The first one compares with the last commit.
- You get a line after every check, except when only tests or docs were edited. Codex and Gemini CLI print it themselves, the others have the AI say it.
- `UserPromptSubmit`, or `Stop` in Antigravity, keeps your last 5 messages to the AI in `.git/backend-checker/asked.json`, at most 2000 characters of each, until the next check. The AI gets them with the changes, to tell which ones you asked for.
- The files are saved as a commit under `refs/worktree/backend-checker`, which isn't on any branch and isn't pushed. Ignored files aren't in it.
- Both versions run from checkouts in `.git/backend-checker`. Whatever they need from outside Git has to be in `share`.
- If there are no requests yet, the AI is asked to write the first ones, starting with the routes that use the edited files, and to run the check once more.
- If some edited lines didn't run, the AI is asked to add requests for up to 20 of them and to run the check once more. An edit that only touches `backend-checker.toml` doesn't start another check.
- If it can't tell which lines ran, that line says so, and the AI isn't asked to do anything.
- If something couldn't be compared, such as when a value to `save` isn't in the answer, the AI gets the reason once. After that only the line says it, until it works and breaks again.
- If an answer has a password or its hash in it, or a request runs the same query five times or more, the AI tells you once, even if the edit didn't cause it. What was listed is in `.git/backend-checker/notes.json`. On GitHub, only the number is printed, since others can read it there.
- If requests already failed before the edit, the AI is asked to look at up to 20 of them. It adds `status` to the ones that are meant to fail and corrects wrong requests. If the backend is wrong, it only tells you. It's asked once per request.
- The AI gets the short report. The one with every change is in `.git/backend-checker/report.txt`.
- If the check can't run, for example because the database is off, the AI gets the error once per edit.
- A check is stopped after 10 minutes.
- `auto on --commits` adds a `post-commit` hook to the project's own Git folder, so nobody else gets it. It compares with the last automatic check, so what an AI edit already went through isn't checked again. It leaves out rebases and commits that aren't made in a terminal, since nobody would see the report. If the project already has hooks, such as from Husky, it prints the line to add.

## What to send

Good requests to have: every endpoint as every kind of user, an upload with a small file from the project, someone else's data, an update that leaves some fields out, a list with a limit, a search for part of a word, and a value right at a limit and one just past it. Take ids and page cursors from earlier answers with `save`: ones you make up can fit in one run and not in the next.
