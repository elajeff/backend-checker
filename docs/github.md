# On GitHub pull requests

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

Files such as `.env` usually aren't there on GitHub. Take them out of `share` for Linux and put the values into `env`, see [settings.md](settings.md#windows-linux-and-macos).
