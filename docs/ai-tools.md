# Using it with AI tools

## After every AI edit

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

If the backend does something else than before the edit, the AI tells you what a user of the app would notice and which edit does it. With Claude Code, Codex and Antigravity it also gets what you wrote since the last check, and starts with the changes you didn't ask for. The ones you did ask for only get one line. If one of the others is fine, say so, and the AI [accepts it](usage.md#changes-you-want).

I asked Claude for a default of 5 articles instead of 10 in the Express RealWorld example, and to tidy up by removing the `orderBy`:

> **People no longer see the newest articles first: the lists I checked now start with the oldest, and asking for just one article gives the oldest one.**  
> You didn't ask for this. You asked for the `orderBy` block to go as a tidy-up, not for a different order.  
> Where: `src/app/routes/article/article.service.ts:79`, where the block was removed  
> Fix: put back `orderBy: { createdAt: 'desc' }` and keep the default of 5.
>
> As you asked: the `orderBy` block is gone, and the default is now 5 instead of 10.

If the backend asks an AI service such as OpenAI, your AI asks you once if a check may do that too. The answer is [kept on your computer](settings.md#calls-to-other-services) and given to both versions, so you pay for each different prompt once.

If there are no requests yet, the AI writes the first ones, and the edit is checked with them. If no request ran an edited line, the AI gets those lines too. It adds requests for them to `backend-checker.toml`, runs the check again and tells you what came out. I asked Claude to lower the oldest age of a pet in Petclinic from 50 years to 30. None of my requests had an old pet, so it added two:

> The run shows the new limit working: a pet born 1996-12-22, one day past 30 years, was accepted (201) before the edit and is now rejected (400) with "Birth date cannot be older than 30 years".

That took 45 seconds on top of the edit. The new requests stay in the file for the next edits.

If it notices [older problems](usage.md#what-it-does), such as a password hash in an answer, the AI tells you once what that means, where it is in the code and how to fix it. It asks before it changes anything.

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

Your dev server can keep running during a check. [How a database in use is copied](usage.md#running-a-check) depends on the database.

## Letting an AI set it up

I gave Claude the RealWorld API and this: "Set up backend-checker in this project. It's already installed, see backend-checker --help. The database is running." It ran `init`, corrected the build and start commands, and wrote 64 requests for two users from the code of the routes. Then it changed a status code to see if the check finds it. That took four minutes.

`backend-checker settings` prints [settings.md](settings.md), so it doesn't need to look for the format.
