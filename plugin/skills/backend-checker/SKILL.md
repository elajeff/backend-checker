---
name: backend-checker
description: Tells whether the last edit changed what the backend does, with the verdict, the values before and after, and the lines that did it. Also sets the checks up, runs one, accepts a change or turns them off. Use it when the user types /backend-checker, asks if the backend still works the same, or asks what an edit changed in it.
---

# backend-checker

It runs the backend from before and after an edit side by side on copies of the database, sends both the same requests and compares what they do. With this plugin it runs by itself after every edit of the backend.

Do what the user wrote after the command. Without anything, show the status.

## Status

Run this in the folder of the backend, where `backend-checker.toml` is:

```sh
backend-checker status --plugin
```

- If the command isn't found, or it doesn't know `status`, go to Install. If there's no `backend-checker.toml`, go to Set up.
- Say in one line whether automatic checks are on, and when the last one ran.
- Give the verdict of the last check in one line, then a table with the request, before, after and the lines that did it. Take them from the output. One row per request, with the difference a user of the app would notice most, and one row for several requests with the same change.
- If a cause is missing, or the output says `cause not found`, write "unknown". Don't guess one.
- For the ones it lists as accepted, say so with the note, and don't offer to accept them again.
- If the last check is older than the last edit, say so and offer to run one.

## Other requests

| The user wants | Do |
| --- | --- |
| A check now | `backend-checker`, or `backend-checker --against <commit>` to compare with another version than the last commit. It can take a minute or two. Answer as for the status |
| Every change | Add `--full` |
| To keep a change | `backend-checker accept "<request>" --note "<why>"`, with the request as it's written in the report. Only if the user said that this change is meant to be there |
| To take that back | Delete the entry in `backend-checker.accepted.toml` |
| Automatic checks off or on | `backend-checker auto off --here` for this project, `git config --unset backend-checker.auto` to turn them on again there |
| Checks after their own commits | `backend-checker auto on --commits`, or `off`. Only for commits made in a terminal. The commit is made first, so a check never stops it |
| To know which commit did it | `backend-checker find <commit before it>` |
| More requests | Read `backend-checker settings`, then add them to `backend-checker.toml` |

## Install

It needs a version that has `backend-checker status`, whatever `--version` says. Ask the user before you install anything. The first two also update it:

- In PowerShell on Windows: `irm https://raw.githubusercontent.com/elajeff/backend-checker/main/install.ps1 | iex`
- On Linux, or macOS with Apple silicon: `curl -fsSL https://raw.githubusercontent.com/elajeff/backend-checker/main/install.sh | sh`
- With Rust: `cargo install --git https://github.com/elajeff/backend-checker`

## Set up

1. The database has to be running. Run `backend-checker init` in the folder of the backend. It writes `backend-checker.toml`, starts a copy of the app, and writes the first requests if the app describes its routes.
2. If it says that something is missing, correct the file. `backend-checker settings` prints every setting.
3. If there are no requests, or some routes were left out, write them from the code of the routes, as `backend-checker settings` says under "What to send". Use two users, so that a missing check on who's asking shows.
4. Run `backend-checker`. Without an edit it has to say that 0 requests changed. Correct requests that fail but shouldn't.
5. Tell the user how many requests there are and which routes have none.
6. If it lists something under "Worth knowing", look it up in the code. Tell the user what each one means for the people who use the app, the file and line, and a short fix. Only fix it if they say yes. It's listed once, and again with `--full`.

7. Ask the user if they also want a check after commits they make themselves in a terminal, without an AI. The commit is made first, so a check never stops it. If yes, run `backend-checker auto on --commits`.

Leave the backend's code as it is while you set this up.
