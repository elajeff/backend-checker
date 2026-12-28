# backend checker

Shows what your backend does differently after an edit. It runs the last commit and your current files side by side, sends both the same requests, and compares the answers, the database queries, the emails and the calls to other services.

## What you need

- The program `backend-checker` on your computer. This plugin doesn't install it. [Running it](https://github.com/elajeff/backend-checker#running-it) has the command for Windows, Linux and macOS.
- Claude Code, in a Git repository with a backend that speaks HTTP.
- For a database, PostgreSQL or SQLite.

## What to ask

- `/backend-checker:backend-checker set it up here` writes the settings and the first requests.
- "Did my last edit change what the API does?" runs a check. You get a table with the values before and after, and the lines that did it.
- "The new sort order is meant to be there, accept it" keeps that change out of the next reports.
- "Which commit broke `GET /orders`?" finds the commit that changed it.

It only runs when you ask. Checks after every AI edit need hooks, which this plugin doesn't have. [After every AI edit](https://github.com/elajeff/backend-checker#after-every-ai-edit) tells how to get them.

## What it does on your computer

- It starts your app at least three times for a check, with the commands from `backend-checker.toml`.
- It copies the database and only changes the copies. If it finds one it can't copy, such as MySQL, it stops unless you allow it. It doesn't find an address that's written in the code.
- The new version runs in your project folder, so files that the app writes end up there.
- In Java, Node and Python, it holds back emails and calls that change something at another service. Calls that only read go through. In other languages everything is really sent, so use test settings there.

[Settings](https://github.com/elajeff/backend-checker/blob/main/docs/settings.md) and [limitations](https://github.com/elajeff/backend-checker#limitations) are in the repository.

## Privacy

I don't get any data. The program has no account and no analytics, and it doesn't call a server of mine.

- The copies of your database are on your computer, and have the same personal data as the original.
- Reports can quote values from answers and queries. They stay in `.git/backend-checker` in your project, and so do saved answers. Delete that folder to remove them.
- Claude reads the report, so what's in it goes to Anthropic like the rest of your chat.
- Your app's own calls to other services go through as described above. An AI service or another host that you add to the settings gets what your app sends it.

## If it doesn't work

- `backend-checker` isn't found: open a new terminal and start Claude Code again after installing it.
- The app doesn't start: the check prints what the app printed. Mostly a file outside Git is missing in `share`, or the database is off.
- Anything else: [open an issue](https://github.com/elajeff/backend-checker/issues).
