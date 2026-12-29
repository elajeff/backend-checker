# Development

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

## To do

- [ ] Try the automatic checks in Antigravity, Gemini CLI and Grok Build
- [ ] Compare SQLite queries in apps that aren't in Python
- [ ] Downloads for Intel Macs and ARM Linux
