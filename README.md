# backend checker

Shows what your backend does differently after an edit. It runs the last commit and your current files side by side, sends both the same requests, and compares the answers, the database queries, and the emails and payments that would've been sent. Emails and calls to other services are only held back and compared in Java, Node and Python.

I write a lot of code with AI tools. A diff shows which lines an edit changed, and the tests show whether the things I thought of still work. Neither tells me that a page now loads every row twice, or that an endpoint stopped checking who's asking.

Built with Rust. It works with any backend that speaks HTTP, whatever language it's written in. It copies PostgreSQL, MySQL, MariaDB and SQLite databases. With SQLite, the queries are only compared in Python apps so far. This is my first attempt at something useful in Rust, so expect a lot of changes.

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

- Starts the last commit and your current files next to each other, each with its own copy of your database.
- Sends both the same requests, as different users if you want. It compares the status, the headers, every JSON field and the SQL behind each answer, and also Redis, WebSockets and written files.
- Holds back emails and calls that change something at another service, and compares them like the rest, in Java, Node and Python.
- Runs the old version twice. Whatever differs between those two runs, such as a random value, isn't reported.
- Names the edited lines behind each change. It undoes parts of the edit and sends the requests again to find them.
- Lists the edited lines that none of your requests ran, in Java, in Python 3.12 or newer, and in Node.
- Lists requests that take much longer than before.

The full list is in [docs/usage.md](docs/usage.md#what-it-does).

## How well it works

I made 17 mistakes of the kind an AI edit can contain in three open-source backends, before reading their tests: a missing owner check, rows loaded one by one, a field that gets wiped, and so on. Then I ran backend checker and each project's own tests on every one.

| Project | Requests | backend checker | Own tests |
| --- | --- | --- | --- |
| [FastAPI template](https://github.com/fastapi/full-stack-fastapi-template) (Python) | 65 | 6 of 6 | 1 of 6 |
| [RealWorld API](https://github.com/gothinkster/node-express-realworld-example-app) (TypeScript) | 81 | 6 of 6 | 0 of 6 |
| [Petclinic REST](https://github.com/spring-petclinic/spring-petclinic-rest) (Java) | 52 | 5 of 5 | 1 of 5 |

Unchanged code and three harmless edits gave 0 changes. One edit that only rewrote a query was listed for 11 requests. A run takes 6 to 10 seconds, and 11 to 20 if a query changed.

I also had a script make 300 small random breaks. It reported 183 of them, and 88 of the 115 others needed a request I didn't have. That's the main weakness: it's only as good as the requests. All the numbers are in [docs/evaluation.md](docs/evaluation.md).

## Before you run it

- **Emails and payments:** in languages other than Java, Node and Python, a check really sends emails and calls to other services, at least three times. Point those settings at something harmless in `env` first.
- **Your database:** the original is only read. An online one is [copied to your machine](docs/settings.md#postgresql-on-another-machine).
- **Other databases:** only one PostgreSQL, MySQL, MariaDB or SQLite database per project is copied. A check stops if it finds the address of another one, such as MongoDB, unless you [allow it](docs/settings.md#app). It doesn't find an address that's written in the code.
- **Passwords:** a recording has the ones you typed in it, so use test accounts.
- **Memory:** three copies of the app run at once.

## Running it

You need Git.

1. Install it. The same command updates it later. On Windows, in PowerShell:

   ```powershell
   irm https://raw.githubusercontent.com/elajeff/backend-checker/main/install.ps1 | iex
   ```

   On Linux, or macOS with Apple silicon:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/elajeff/backend-checker/main/install.sh | sh
   ```

   You can also extract the file from [GitHub Releases](../../releases/latest) to a folder in your `PATH`, or build it with `cargo install --git https://github.com/elajeff/backend-checker`. The files aren't signed, so your system may warn you the first time.

2. In the folder of your backend, with its database running:

   ```sh
   backend-checker init
   ```

   It writes `backend-checker.toml` and starts a copy, to see if that works. It knows Spring Boot, Django, FastAPI, Flask and Node projects with a start script. For others, [write the file yourself](docs/settings.md).

3. Get some requests, in [one of three ways](docs/usage.md#getting-requests):
   - If the app has an OpenAPI description, `init` writes the first ones itself.
   - Stop your dev server, run `backend-checker record 8000` with the port it normally uses, and click through your app.
   - Turn on the [automatic checks](#after-every-ai-edit), and your AI is asked to write them after its next edit.

4. After an edit:

   ```sh
   backend-checker
   ```

   It exits with 0 if nothing changed, 1 if something did or got much slower, and 2 on an error.

`--full` prints every change. `backend-checker accept` [stops listing a change you want](docs/usage.md#changes-you-want), and `backend-checker find v1.2` [names the commits](docs/usage.md#which-commit-did-it) since `v1.2` that changed something.

## After every AI edit

With the plugin, a check runs whenever the AI has changed files and finished its answer. You get one line if nothing changed. Otherwise the AI tells you what a user of the app would notice and which edit does it.

- Claude Code: `/plugin marketplace add elajeff/backend-checker`, then `/plugin install backend-checker@backend-checker`
- Codex: `codex plugin marketplace add elajeff/backend-checker`, then `codex plugin add backend-checker@backend-checker`. Allow its hooks with `/hooks`

Without it, `backend-checker auto on` turns the checks on in every AI tool you've used on this machine, and `backend-checker auto off` turns them off. I've tried Claude Code, Codex, and Copilot in VS Code, but not Antigravity, Gemini CLI or Grok Build yet.

I asked Claude for a default of 5 articles instead of 10 in the Express RealWorld example, and to tidy up by removing the `orderBy`:

> **People no longer see the newest articles first: the lists I checked now start with the oldest, and asking for just one article gives the oldest one.**  
> You didn't ask for this. You asked for the `orderBy` block to go as a tidy-up, not for a different order.  
> Where: `src/app/routes/article/article.service.ts:79`, where the block was removed  
> Fix: put back `orderBy: { createdAt: 'desc' }` and keep the default of 5.
>
> As you asked: the `orderBy` block is gone, and the default is now 5 instead of 10.

More in [docs/ai-tools.md](docs/ai-tools.md). There's also [an action](docs/github.md) that writes the report into a comment on GitHub pull requests.

## Tests

```sh
cargo test                       # without a database
cargo test -- --include-ignored  # also the ones that need a database, Python, Java or Node
```

The database tests create and drop databases, so use a throwaway server. [docs/development.md](docs/development.md) has the variables they read.

## Project layout

| Path | Contents |
| --- | --- |
| `src/check.rs`, `src/run.rs`, `src/requests.rs` | Running the versions side by side and sending the requests |
| `src/init.rs`, `src/routes.rs`, `src/record.rs` | Writing the settings file and the first requests |
| `src/database.rs`, `src/mysql.rs`, `src/sqlite.rs`, `src/redis.rs` | Giving each version its own data |
| `src/compare.rs`, `src/cause.rs` | Finding what changed, and the edit behind it |
| `src/auto.rs`, `plugin/`, `claude-directory/` | Checking after an AI edit, and the plugins |
| `action.yml`, `install.sh`, `install.ps1` | The GitHub action and the install scripts |
| `examples/test_app.rs`, `tests/` | A small backend for the tests, and the tests |

Every file is listed in [docs/development.md](docs/development.md#project-layout).

## More docs

- [Using it](docs/usage.md): everything a check does, ways to get requests, and reading the report
- [Settings](docs/settings.md): the settings file, databases, WebSockets and recording
- [AI tools](docs/ai-tools.md), [GitHub pull requests](docs/github.md), [test results](docs/evaluation.md) and [development](docs/development.md)

## Limitations

- It only sees what your requests touch. If an edit breaks an endpoint you don't send anything to, the output doesn't change.
- A query that's only slow with a lot of data stays fast on a small development database.
- A request that already fails in the old version can't show what an edit does to the code after that point. It's listed.
- In languages other than Java, Node and Python, it can't tell which edited lines ran. Written files are only compared in Node and Python.
- A list that the app returns in random order can sometimes show up as a change.
- Pulling or switching branches looks like one big edit to the automatic checks.
- <a id="to-do"></a>There are no downloads for Intel Macs and ARM Linux yet.

The full list is in [docs/usage.md](docs/usage.md#limitations), and what's planned in [docs/development.md](docs/development.md#to-do).

## License

MIT. See [LICENSE](LICENSE).
