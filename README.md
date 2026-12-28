This is my first attempt at creating something useful in Rust so on the off chance someone finds this & wishes to use it, expect a lot of changes & please excuse any mistakes.

# backend checker

Shows what your backend does differently after an edit. It runs the last commit and your current files side by side, sends both the same requests, and compares the answers, the database queries, and the emails and payments that would've been sent.

I write a lot of code with AI tools. A diff shows which lines an edit changed, and the tests show whether the things I thought of still work. Neither tells me that a page now loads every row twice, or that an endpoint stopped checking who's asking.

Built with Rust. It works with any backend that speaks HTTP, whatever language it's written in. It copies PostgreSQL, MySQL, MariaDB and SQLite databases. With SQLite, the queries are only compared in Python apps so far.

## What it looks like

Someone simplifies `deleteComment` in the [RealWorld example API](https://github.com/gothinkster/node-express-realworld-example-app) and drops the check on who wrote the comment:

```
DELETE /api/articles/{ola_slug}/comments/{ola_comment} as ria
DELETE /api/articles/{ria_slug}/comments/{ria_comment} as ola
  status 404 -> 200
  6 statements changed
  because of src/app/routes/article/article.service.ts:528

GET /api/articles/{ola_slug}/comments as ola
  comments: 1 -> 0 items, gone: {"id":2,"body":"hi","createdAt":"2026-12-26T16:05:30.622Z","updatedAt":"2026-12-...
  3 statements changed
  because of src/app/routes/article/article.service.ts:528

DELETE /api/articles/{ria_slug}/comments/{ria_comment} as ria
  status 200 -> 404
  6 statements changed
  because of src/app/routes/article/article.service.ts:528
```

and below that, the lines behind it:

```
It doesn't happen without these edits:
  src/app/routes/article/article.service.ts:528
    - const comment = await prisma.comment.findFirst({
    -   where: {
    -     id,
    -     author: {
    -       id: userId,
    -     },
    - and 10 more lines
    + const comment = await prisma.comment.findUnique({ where: { id } });
```

Ria and Ola can now delete each other's comments. None of that project's own tests notice.

## What it does

- Checks out the last commit next to your files, then builds and starts both. `--against <commit>` compares with another one.
- Gives each version its own copy of your database. The original is only read, and [an online one](docs/settings.md#postgresql-on-another-machine) is copied to your machine.
- Sends the requests from your settings file, as different users if you want. It can record them while you use the app.
- Compares the status, the headers, every JSON field and the SQL each request ran, with the values in it. A small proxy in front of PostgreSQL or MySQL notes the statements, and Python tells which ones SQLite gets, so the app needs no plugin.
- Holds back emails and calls that change something at another service, and compares them like the rest. The app gets an empty answer, as if it had worked. This works in Java, Node and Python.
- Compares what the app writes to [its Redis](docs/settings.md#redis), and the jobs it puts into a queue there.
- Compares the messages it sends over [WebSockets](docs/settings.md#websockets), also the ones that a request of someone else causes.
- Compares the files a request writes or deletes, in Node and Python. A request can also [upload one](docs/settings.md#request).
- Runs the old version twice. Whatever differs between those two runs, such as a random value or a scheduled job, isn't reported.
- Counts queries that come long after their answer, such as the ones of a worker, over the whole run. If an edit adds or removes one, it's listed under `In the background`.
- Lists requests that take much longer than before, at least three times as long and 100 ms more. Both versions run again to be sure.
- Names the edited lines behind each change. It undoes parts of the edit and sends the requests again, and only names lines if the change is gone without them. If it finds none, it says `cause not found`.
- Tells a new id from a wrong one. Ids that were in your data have to stay the same, and new ones have to turn up in the same places. Times made during a run are compared with its start.
- Runs by itself after an AI tool edits something, if you turn that on.
- Lists the edited lines that none of your requests ran, for backends in Java, in Python 3.12 or newer, or in Node. In other languages it says that it can't tell.
- Points out problems that can be older than the edit: a password or its hash in an answer, and a request that runs the same query five times or more. Each is listed once, and again with `--full`.
- Lists the endpoints none of your requests go to, if the app has an OpenAPI description.

## Running it

You need Git. On Windows, run this in PowerShell:

```powershell
irm https://raw.githubusercontent.com/elajeff/backend-checker/main/install.ps1 | iex
```

On Linux, or macOS with Apple silicon:

```sh
curl -fsSL https://raw.githubusercontent.com/elajeff/backend-checker/main/install.sh | sh
```

The same command updates it later. You can also download the file from [GitHub Releases](../../releases/latest) and extract it to a folder in your `PATH`. The files aren't signed, so your system may warn you the first time.

Or build it yourself with [Rust](https://rustup.rs):

```sh
cargo install --git https://github.com/elajeff/backend-checker
```

In the folder of your backend, with its database running:

```sh
backend-checker init
```

It looks at how the project is built and started and which database it uses, and writes that to `backend-checker.toml`. Then it starts a copy, to see if that works. For a Node project the file looks like this:

```toml
[app]
share = ["node_modules", ".env"]
build = "npm run build"
start = "npm run start"

[app.env]
DATABASE_URL = "postgresql://app:app@127.0.0.1:{db_port}/{db_name}"
PORT = "{port}"

[database]
url = "postgresql://app:app@localhost:5432/app"
```

`{port}`, `{db_port}` and `{db_name}` are filled in for each version. `init` knows Spring Boot, Django, FastAPI, Flask and Node projects with a start script. For anything else, or if your project does it another way, write the file yourself. If it finds Redis, each version also gets [its own](docs/settings.md#redis). Every setting is in [docs/settings.md](docs/settings.md).

Then it needs some requests. If the app has an OpenAPI description and a database that was found, `init` writes the first ones itself, from the routes. FastAPI has one from the start, and Spring Boot, NestJS and Flask have packages for it. On a copy it signs up two users, creates something as the first one, reads and changes it, and tries the same as the second one. It only keeps requests that work, or that the second user isn't allowed to send. The other routes are listed with the answer they gave. This is how far that got in four projects:

| Project | Requests | Users |
| --- | --- | --- |
| [FastAPI template](https://github.com/fastapi/full-stack-fastapi-template) | 22 | 2 |
| [Petclinic REST](https://github.com/spring-petclinic/spring-petclinic-rest) (Spring Boot) | 39 | none, it has no login |
| [microblog-api](https://github.com/miguelgrinberg/microblog-api) (Flask) | 36 | 2 |
| [nestjs-boilerplate](https://github.com/brocoders/nestjs-boilerplate) | 8, the rest needs an admin or a real email | 2 |

`backend-checker requests` does this later, if the settings file has no requests yet. Without such a description, turn on the [automatic checks](#after-every-ai-edit). After its next edit your AI is asked to write the first requests from the code of the routes. In [spring-boot-realworld-example-app](https://github.com/gothinkster/spring-boot-realworld-example-app), Claude had 116 of them for every REST route after three minutes.

Or stop your dev server and record some on the port it normally uses:

```sh
backend-checker record 8000
```

Use your frontend, an API client or curl as usual, starting with the login, and press Enter when you're done. The requests are added to the settings file:

```toml
[users.user1]
headers = { authorization = "Bearer {token}" }

[[request]]
send = "POST /login"
body = { email = "ria@example.com", password = "example" }
save = { token = "token" }

[[request]]
send = "GET /notes?limit=1"
as = "user1"
```

The token changes with every login, so it's saved from the first answer and used from there. You can edit these or write your own. The recording has the passwords you typed in it, so use test accounts.

Then, after an edit:

```sh
backend-checker
```

It exits with 0 if nothing changed, 1 if something did or got much slower, and 2 on an error or if an answer lacks a value it has to save.

A change that many requests have in common is printed once, with the values of the first one. If a request fails after the edit, the later ones that need its id or token are only named, since they'd fail whatever the edit did to them. `--full` prints every change of every request.

### What caused a change

If the edit has several parts, more versions run after the check, two at a time, each without some of the parts. A change that's gone in one of them comes from the parts that are missing there. The search ends after 16 versions or a minute. If that's too short, or a version doesn't start without some of the parts, the report says `because of one or more of` and lists what's left.

If the new version doesn't start at all, it looks for the edit that broke it in the same way.

### Changes you want

```sh
backend-checker accept "GET /notes" --note "newest first now"
```

This accepts what the last check found for that request, and `accept --all` accepts all of it. Accepted changes aren't listed until you commit the edit, only counted:

```
0 of 65 requests changed
Changes that aren't listed because you accepted them: 405
```

They're saved in `backend-checker.accepted.toml`, which you can read, edit and commit:

```toml
[[accepted]]
request = "GET /notes"
change = "answer: the items are in another order"
exact = "7e677828b6d161c0"
since = "7dfd593a51e17b0160edcb18ce3ea0b4e927f6c8"
note = "newest first now"
```

`exact` stands for all the values in the change. If the next edit gives the request another status, another query or one more field, that's a different change, and it's listed. Ids and times that every run makes anew don't count. To take a decision back, delete its entry.

### Requests that got slower

Some edits change neither the answer nor the SQL. In the RealWorld API I raised the cost of the password hash from 10 to 13, and the report ended with this:

```
Slower than before:
  POST /api/users: 97 ms -> 397 ms
  POST /api/users/login: 52 ms -> 357 ms
```

### Letting an AI set it up

I gave Claude the RealWorld API and this: "Set up backend-checker in this project. It's already installed, see backend-checker --help. The database is running." It ran `init`, corrected the build and start commands, and wrote 64 requests for two users from the code of the routes. Then it changed a status code to see if the check finds it. That took four minutes.

`backend-checker settings` prints [docs/settings.md](docs/settings.md), so it doesn't need to look for the format.

### Lines your requests don't reach

"0 changed" doesn't mean much if no request gets to the edit. In Java, Python and Node projects those lines are listed below the report. Here I changed the oldest age of a pet in Petclinic from 50 years to 30:

```
0 of 52 requests changed

No request ran these edited lines:
  src/main/java/org/springframework/samples/petclinic/rest/validation/PetAgeValidator.java:30: "Birth date cannot be older than 30 years"
```

Add a request that gets there, here one with an older pet, and run it again. [docs/settings.md](docs/settings.md#edited-lines-that-didnt-run) has the details.

### Requests that already failed

If a request got an error before the edit too, the code behind that error never ran, so an edit there wouldn't show. Those requests are listed below the report. In a small notes app it looks like this:

```
0 of 4 requests changed

These already failed before the edit:
  POST /login: 401 {"error": "wrong password"}
  POST /notes: 422 {"error": "title is missing"}
  GET /tags: 500 {"error": "'NoneType' object is not iterable"}
If one is meant to fail, add the status to it, such as `status = 404`.
```

Here the login is meant to fail and gets `status = 401`, the second request sends the wrong field, and the last one is a bug in the app.

### Which commit did it

```sh
backend-checker find v1.2
```

This goes through the commits after `v1.2` and prints the ones that changed something, each with its changes. Edits you haven't committed count as the last one. It doesn't run every commit: if two versions behave the same, it skips the ones in between.

### After every AI edit

Install the plugin in the AI tool you use. It needs the program too, and offers to install it if it isn't there.

| Tool | Install | Command in the chat |
| --- | --- | --- |
| Claude Code | `/plugin marketplace add elajeff/backend-checker`, then `/plugin install backend-checker@backend-checker` | `/backend-checker:backend-checker` |
| Codex | `codex plugin marketplace add elajeff/backend-checker`, then `codex plugin add backend-checker@backend-checker`. Allow its hooks with `/hooks` | `$backend-checker` |
| Antigravity | Clone this repository, then `agy plugin install ./backend-checker/plugin` | `/backend-checker` |

The command shows if the checks are on, when the last one ran, its verdict, and a table with the values before and after and the lines that did it. You can also write what you want after it, such as `set it up here`, `check now` or `turn it off here`. In a terminal, `backend-checker status` prints the same.

Without the plugin, this turns the checks on in every tool you've used on this machine, but there's no command in the chat:

```sh
backend-checker auto on
```

From then on it checks whenever the AI has changed files and finished its answer. You get a line in the chat after every check, such as `Backend checked: 23 requests, nothing changed.`

If the backend does something else than before the edit, the AI tells you what a user of the app would notice and which edit does it. With Claude Code, Codex and Antigravity it also gets what you wrote since the last check, and starts with the changes you didn't ask for. The ones you did ask for only get one line. If one of the others is fine, say so, and the AI [accepts it](#changes-you-want).

I asked Claude for a default of 5 articles instead of 10 in the Express RealWorld example, and to tidy up by removing the `orderBy`:

> **People no longer see the newest articles first: the lists I checked now start with the oldest, and asking for just one article gives the oldest one.**  
> You didn't ask for this. You asked for the `orderBy` block to go as a tidy-up, not for a different order.  
> Where: `src/app/routes/article/article.service.ts:79`, where the block was removed  
> Fix: put back `orderBy: { createdAt: 'desc' }` and keep the default of 5.
>
> As you asked: the `orderBy` block is gone, and the default is now 5 instead of 10.

If the backend asks an AI service such as OpenAI, your AI asks you once if a check may do that too. The answer is [kept on your computer](docs/settings.md#calls-to-other-services) and given to both versions, so you pay for each different prompt once.

If there are no requests yet, the AI writes the first ones, and the edit is checked with them. If no request ran an edited line, the AI gets those lines too. It adds requests for them to `backend-checker.toml`, runs the check again and tells you what came out. I asked Claude to lower the oldest age of a pet in Petclinic from 50 years to 30. None of my requests had an old pet, so it added two:

> The run shows the new limit working: a pet born 1996-12-22, one day past 30 years, was accepted (201) before the edit and is now rejected (400) with "Birth date cannot be older than 30 years".

That took 45 seconds on top of the edit. The new requests stay in the file for the next edits.

If it notices [older problems](#what-it-does), such as a password hash in an answer, the AI tells you once what that means, where it is in the code and how to fix it. It asks before it changes anything.

It also gets the requests that already failed before the edit, once each. It marks the ones that are meant to fail, corrects the ones that are written wrong, and tells you if the backend has the bug. It doesn't change the backend.

In languages where it can't follow the lines, such as Go, the line says that it can't tell if the edit was tried.

It only runs in projects with a `backend-checker.toml`. If much of the repository isn't the backend, list the backend's paths in `watch` and edits elsewhere are skipped:

```toml
[app]
watch = ["src/main", "pom.xml"]
```

| Command | What it does |
| --- | --- |
| `backend-checker auto off` | Turns it off everywhere |
| `backend-checker auto off --here` | Turns it off in this project |
| `backend-checker auto on --here` | Turns it on in this project only |
| `backend-checker auto on --commits` | Also checks commits you make yourself in a terminal, in this project. `init` asks if you want that. The commit is made first, so a check never stops it |
| `backend-checker auto` | Says if it's on here, and for which tools |

With it off, run `backend-checker` yourself or ask the AI to.

| Tool | During the check | Tried |
| --- | --- | --- |
| Claude Code | You can go on | Yes |
| Codex | It waits. Allow the hook once with `/hooks` | Yes |
| Copilot | It waits | Yes, in VS Code |
| Antigravity | It waits | Not yet, neither the plugin nor `auto on` |
| Gemini CLI | It waits | Not yet |
| Grok Build, formerly Cursor (desktop app only) | It waits | Not yet |

The last three are built from their documentation. If you use one of them, tell me how it went.

Your dev server can keep running. If something is connected to the database, it's copied with `pg_dump` from PostgreSQL's container, or from your machine if it doesn't run in Docker. MySQL and MariaDB are always copied with their own tools, and [a server in memory](docs/settings.md#mysql-and-mariadb) makes that a lot faster.

### On GitHub pull requests

The action in this repository compares a pull request with its base and writes the report into a comment. After the next push it updates that comment. Install the project and create a database with some test data as you do for your own tests, for example like this:

```yaml
name: Backend

on: pull_request

permissions:
  contents: read
  pull-requests: write

jobs:
  compare:
    runs-on: ubuntu-latest
    services:
      postgres:
        image: postgres:18
        env: { POSTGRES_PASSWORD: test, POSTGRES_DB: app }
        ports: ["5432:5432"]
        options: --health-cmd pg_isready --health-interval 2s --health-retries 30
    steps:
      - uses: actions/checkout@v7
      - run: npm ci
      - run: psql postgresql://postgres:test@127.0.0.1:5432/app -f test-data.sql
      - uses: elajeff/backend-checker@main
```

It needs `backend-checker.toml` in Git, and `with: { config: api/backend-checker.toml }` if that's in a folder. A change doesn't fail the job, since it can be meant to be there. An app that doesn't start does. If you accept a change and commit `backend-checker.accepted.toml`, it isn't in the comment anymore, as long as the test data is the same as yours.

Files such as `.env` usually aren't there on GitHub. Take them out of `share` for Linux and put the values into `env`, see [docs/settings.md](docs/settings.md#windows-linux-and-macos).

## How well it works

I made 17 mistakes of the kind an AI edit can contain in three open-source backends, before reading their tests: a missing owner check, rows loaded one by one, a field that gets wiped, and so on. Then I ran backend checker and each project's own tests on every one.

| Project | Requests | backend checker | Own tests |
| --- | --- | --- | --- |
| [FastAPI template](https://github.com/fastapi/full-stack-fastapi-template) (Python) | 65 | 6 of 6 | 1 of 6 |
| [RealWorld API](https://github.com/gothinkster/node-express-realworld-example-app) (TypeScript) | 81 | 6 of 6 | 0 of 6 |
| [Petclinic REST](https://github.com/spring-petclinic/spring-petclinic-rest) (Java) | 52 | 5 of 5 | 1 of 5 |

- Unchanged code: 0 changes reported in all three. Three harmless edits: also 0.
- One edit that only rewrote a query, without making anything worse, was listed for 11 requests.
- A run takes 6 to 10 seconds, and 11 to 20 if a query changed.
- I recorded the same requests with `backend-checker record` and ran all 21 edits again. It found the same 17 mistakes and stayed quiet on the same three edits.
- An early prototype missed two of the mistakes, because I had no request that updated only a title or searched for part of a name. With those two requests in the list they show up. That's the main weakness: it's only as good as the requests.
- Four login tests in the RealWorld API fail as shipped because of the order of their imports. I fixed the order in my copy.

I wrote those mistakes myself, so I also had a script make 300 small breaks: a flipped condition, a removed line, another number, a missing annotation. They were picked at random, at most a quarter of one kind, in the same three backends and in [request-tracker](https://github.com/elajeff/request-tracker), my own Java backend. I didn't add any requests for them.

| | FastAPI template | RealWorld API | Petclinic REST | request-tracker |
| --- | --- | --- | --- | --- |
| Breaks | 70 | 70 | 70 | 90 |
| Reported | 31 | 57 | 37 | 58 |
| App didn't start, shown as an error | 1 | 1 | 0 | 0 |
| No request runs that line | 20 | 9 | 16 | 11 |
| The line runs, but showing the break takes another request | 12 | 2 | 2 | 16 |
| Changes nothing in this setup | 5 | 1 | 15 | 5 |
| Only changes an email | 1 | 0 | 0 | 0 |

I went through all 115 that weren't reported. None had a different answer or query that backend checker overlooked. Most of them need a request I didn't have: a name of 256 characters, a page that's exactly full, or an update that sends only one field.

In the Python and Java backends, no request ran the line of 47 breaks. The list of edited lines that no request ran had 41 of them. In the other six my script had put a `;` or an empty line in place of the code, and they were listed once I deleted the line instead. It never listed a line that had run. In the RealWorld API it listed all 9, with source maps turned on in its build and the removed lines deleted.

To see if it names the right lines, I put one to three of the reported breaks into the first three backends at once, next to a few harmless edits. That made 104 edits with 527 parts, and 1550 requests changed.

| Requests | What the report named |
| --- | --- |
| 1398 | Every break that changed the request |
| 84 | One break that changed it, with another one hidden behind it |
| 30 | `one or more of`, with the right one among them |
| 14 | `cause not found` |
| 24 | Other edits too |

Two in the last group are lists that Petclinic returns in random order, so the named edit has nothing to do with them. For the others, a version without some of the parts hadn't started, and I took that as a sign that they're needed. Such a change now gets `one or more of`. The 14 without a cause were all in one edit, and they got one when I ran it again. My computer was busy with other things during this. A check took 47 seconds in the middle, and 17 seconds to 6 minutes overall.

I also gave Claude the lines of the 88 breaks that only needed another request, without saying what was broken. The requests it wrote showed 57 of them.

I ran it 52 times on unchanged code, 13 times per backend and two at a time. It reported nothing in all 52.

## Tests

```sh
cargo test                       # without a database
cargo test -- --include-ignored  # also the ones that need a database, Python, Java or Node
```

The database tests read `TEST_DATABASE_URL`, such as `postgresql://postgres:test@127.0.0.1:5432`. They create and drop databases there, so use a throwaway server. The MySQL test reads `TEST_MYSQL_URL`, such as `mysql://root:test@127.0.0.1:3306`, and needs `pymysql` for Python. The Redis test reads `TEST_REDIS_URL`, such as `redis://127.0.0.1:6379`. GitHub Actions runs the tests on Linux and Windows, and the database tests on Linux with PostgreSQL 14 to 18, with Supabase's image, and with PgBouncer in front of the original. They run with Redis 8 and once with Valkey 9.

## Project layout

| Path | Contents |
| --- | --- |
| `src/main.rs` | Options |
| `src/check.rs` | Running the versions side by side, and printing what came out |
| `src/settings.rs` | The settings file |
| `src/files.rs` | Comparing the files an app writes |
| `src/socket.rs` | WebSockets, and comparing what comes over them |
| `src/redis.rs`, `src/monitor.rs` | A Redis for each version, and comparing what's written to it |
| `src/notes.rs` | Passwords in answers, and queries that run for each row |
| `src/commits.rs` | Checks after commits |
| `src/find.rs` | Going through the commits to find a change |
| `src/auto.rs`, `src/switch.rs` | Checking after an AI edit, and turning that on and off |
| `src/init.rs`, `src/init/database.rs` | Writing the first settings file, and finding the database for it |
| `src/checkout.rs`, `src/app.rs`, `src/database.rs`, `src/sqlite.rs` | Checking out a version, starting an app, copying the database |
| `src/mysql.rs`, `src/mysql/proxy.rs` | Copying a MySQL or MariaDB database, and noting its statements |
| `src/record.rs`, `src/recording.rs` | Recording requests, and writing them as settings |
| `src/routes.rs` | Writing the first requests from the app's OpenAPI description |
| `src/status.rs` | What the last check found |
| `plugin/` | The plugin for Claude Code, Codex and Antigravity |
| `claude-directory/` | The same for Claude's plugin directory, without hooks |
| `install.sh`, `install.ps1` | Installing the latest release |
| `action.yml`, `action.sh` | The comment on GitHub pull requests |
| `src/requests.rs`, `src/run.rs` | Sending the requests to one version |
| `src/proxy.rs`, `src/log.rs`, `src/parameters.rs`, `src/sql.rs` | Noting the SQL statements and the values in them |
| `src/compare.rs`, `src/answers.rs` | Finding the requests that changed, and what's different in their answers |
| `src/cause.rs` | Undoing parts of an edit to find what caused a change |
| `src/accepted.rs` | Remembering the changes you accepted |
| `src/values.rs` | Telling new ids and times from wrong ones |
| `src/edits.rs`, `src/follow.rs` | Finding the edited lines, and which of them ran |
| `src/outside.rs`, `src/mail.rs`, `src/hold.js`, `src/hold.py` | Holding back emails and calls to other services |
| `src/follow.py`, `src/follow.js`, `src/jvm.rs` | Following the lines in Python, Node and Java, and opening the copy of a SQLite file |
| `src/endpoints.rs`, `src/report.rs`, `src/progress.rs` | Endpoints without a request, the report, and how far a check is |
| `examples/test_app.rs`, `tests/` | A small backend for the tests, and the tests |

## Limitations

- It only sees what your requests touch. If an edit breaks an endpoint you don't send anything to, the output doesn't change. The same goes for input you never send, such as a text that's too long.
- A request that already fails in the old version can't show what an edit does to the code after that point. It's listed, unless its `status` says that it's meant to fail.
- A query that's only slow with a lot of data stays fast on a small development database.
- Written files are only compared in Node and Python, and only if the app writes them itself and not with a native library such as Sharp. Emails and calls to other services are compared in Java, Node and Python.
- Queries that come long after their answer are only compared by how often they're sent, not by the values in them. If a scheduled job sends the same query, it's only listed when it's new or gone.
- If an edit removes a query that only came more than a second after the last request, the check can miss that. If another query changed too, it watches for 5 seconds.
- After three requests that never get an answer, the rest aren't sent. The report says how many are missing.
- Recording leaves out uploads, WebSockets, streams and Next.js server actions. If your login is a server action, [set its cookie yourself](docs/settings.md#recording). A CSRF token that goes from a cookie into a header isn't updated, so those requests get a 403.
- Three copies of the app run at once, two of the old version and one of the new.
- Only PostgreSQL, MySQL, MariaDB and SQLite are copied, and one database per project. A check stops if it finds the address of another one, such as MongoDB, unless you [allow it](docs/settings.md#app) to change that one. An address that's written in the code isn't found.
- Pulling or switching branches looks like one big edit to the automatic checks.
- Emails and calls to other services are only held back [in Java, Node and Python](docs/settings.md#calls-to-other-services). In other languages a check really sends them, at least three times. Point email and payment settings at something harmless in `env` there.
- A list that the app returns in random order, such as a Java `Set`, isn't reported if any request got it in two orders from the old version. If that list is in only one or two answers, it can still show up as a change, and get an edit as its cause that has nothing to do with it.
- `find` runs the versions one after another, so a scheduled job can land in only one of them and show up as a change.

## To do

- [ ] Try the automatic checks in Antigravity, Gemini CLI and Grok Build
- [ ] Compare SQLite queries in apps that aren't in Python
- [ ] Find MySQL and MariaDB in `init`
- [ ] Downloads for Intel Macs and ARM Linux

## License

MIT. See [LICENSE](LICENSE).
