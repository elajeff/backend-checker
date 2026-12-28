---
name: backend-checker
description: Runs the backend from before and after an edit side by side and shows what it does differently, with the lines that did it. Use it when the user asks for a check with backend-checker, asks if the backend still works the same, asks what an edit changed in it, or wants to set backend-checker up.
---

# backend-checker

It runs the last commit and the current files on copies of the database, sends both the same requests and compares what they do.

The program has to be installed. If the command isn't found, or it doesn't know `status`, tell the user and link to https://github.com/elajeff/backend-checker#running-it. They install it themselves.

Do what the user asked for. If they only typed the command, show the status.

| The user wants | Do |
| --- | --- |
| The status | `backend-checker status`, in the folder with `backend-checker.toml` |
| A check | `backend-checker`, or `backend-checker --against <commit>` to compare with another version than the last commit. It can take a minute or two |
| Every change | Add `--full` |
| To keep a change | `backend-checker accept "<request>" --note "<why>"`, with the request as it's written in the report. Only if the user said that this change is meant to be there |
| To take that back | Delete the entry in `backend-checker.accepted.toml` |
| To know which commit did it | `backend-checker find <commit before it>` |
| More requests | Read `backend-checker settings`, then add them to `backend-checker.toml` |
| Checks after every edit | This plugin only runs when it's asked. Link to https://github.com/elajeff/backend-checker#after-every-ai-edit, where the user can turn them on |

If there's no `backend-checker.toml`, offer to set it up.

## Answer

- Give the verdict in one line, then a table with the request, before, after and the lines that did it. One row per request, with the difference a user of the app would notice most, and one row for several requests with the same change.
- If a cause is missing, or the output says `cause not found`, write "unknown". Don't guess one.
- For the ones it lists as accepted, say so with the note.
- If the last check is older than the last edit, say so and offer to run one.
- For what's listed under "Worth knowing", find the place in the code, say what it means for the people who use the app, and offer a fix. Only fix it if the user says yes.

## Set up

1. The database has to be running. Run `backend-checker init` in the folder of the backend. It writes `backend-checker.toml`, starts a copy of the app, and writes the first requests if the app describes its routes.
2. If it says that something is missing, correct the file. `backend-checker settings` prints every setting.
3. If there are no requests, or some routes were left out, write them from the code of the routes, as `backend-checker settings` says under "What to send". Use two users, so that a missing check on who's asking shows.
4. Run `backend-checker`. Without an edit it has to say that 0 requests changed. Correct requests that fail but shouldn't.
5. Tell the user how many requests there are and which routes have none.

Leave the backend's code as it is while you set this up.
