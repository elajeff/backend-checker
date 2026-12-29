# Using backend checker

The [README](../README.md) has the short version. Every setting is in [settings.md](settings.md).

## What it does

- Checks out the last commit next to your files, then builds and starts both. `--against <commit>` compares with another one.
- Gives each version its own copy of your database. The original is only read, and [an online one](settings.md#postgresql-on-another-machine) is copied to your machine.
- Sends the requests from your settings file, as different users if you want. It can record them while you use the app.
- Compares the status, the headers, every JSON field and the SQL each request ran, with the values in it. A small proxy in front of PostgreSQL or MySQL notes the statements, and Python tells which ones SQLite gets, so the app needs no plugin.
- Holds back emails and calls that change something at another service, and compares them like the rest. The app gets an empty answer, as if it had worked. This works in Java, Node and Python.
- Compares what the app writes to [its Redis](settings.md#redis), and the jobs it puts into a queue there.
- Compares the messages it sends over [WebSockets](settings.md#websockets), also the ones that a request of someone else causes.
- Compares the files a request writes or deletes, in Node and Python. A request can also [upload one](settings.md#request).
- Runs the old version twice. Whatever differs between those two runs, such as a random value or a scheduled job, isn't reported.
- Counts queries that come long after their answer, such as the ones of a worker, over the whole run. If an edit adds or removes one, it's listed under `In the background`.
- Lists requests that take much longer than before, at least three times as long and 100 ms more. Both versions run again to be sure.
- Names the edited lines behind each change. It undoes parts of the edit and sends the requests again, and only names lines if the change is gone without them. If it finds none, it says `cause not found`.
- Tells a new id from a wrong one. Ids that were in your data have to stay the same, and new ones have to turn up in the same places. Times made during a run are compared with its start.
- Runs by itself after an AI tool edits something, if you turn that on.
- Lists the edited lines that none of your requests ran, for backends in Java, in Python 3.12 or newer, or in Node. In other languages it says that it can't tell.
- Points out problems that can be older than the edit: a password or its hash in an answer, and a request that runs the same query five times or more. Each is listed once, and again with `--full`.
- Lists the endpoints none of your requests go to, if the app has an OpenAPI description.

## Setting it up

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

`{port}`, `{db_port}` and `{db_name}` are filled in for each version. `init` knows Spring Boot, Django, FastAPI, Flask and Node projects with a start script. For anything else, or if your project does it another way, write the file yourself. If it finds Redis, each version also gets [its own](settings.md#redis). Every setting is in [settings.md](settings.md).

## Getting requests

A check needs some requests to send. If the app has an OpenAPI description and a database that was found, `init` writes the first ones itself, from the routes. FastAPI has one from the start, and Spring Boot, NestJS and Flask have packages for it. On a copy it signs up two users, creates something as the first one, reads and changes it, and tries the same as the second one. It only keeps requests that work, or that the second user isn't allowed to send. The other routes are listed with the answer they gave. This is how far that got in four projects:

| Project | Requests | Users |
| --- | --- | --- |
| [FastAPI template](https://github.com/fastapi/full-stack-fastapi-template) | 22 | 2 |
| [Petclinic REST](https://github.com/spring-petclinic/spring-petclinic-rest) (Spring Boot) | 39 | none, it has no login |
| [microblog-api](https://github.com/miguelgrinberg/microblog-api) (Flask) | 36 | 2 |
| [nestjs-boilerplate](https://github.com/brocoders/nestjs-boilerplate) | 8, the rest needs an admin or a real email | 2 |

`backend-checker requests` does this later, if the settings file has no requests yet. Without such a description, turn on the [automatic checks](ai-tools.md). After its next edit your AI is asked to write the first requests from the code of the routes. In [spring-boot-realworld-example-app](https://github.com/gothinkster/spring-boot-realworld-example-app), Claude had 116 of them for every REST route after three minutes.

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

## Running a check

After an edit:

```sh
backend-checker
```

It exits with 0 if nothing changed, 1 if something did or got much slower, and 2 on an error or if an answer lacks a value it has to save.

A change that many requests have in common is printed once, with the values of the first one. If a request fails after the edit, the later ones that need its id or token are only named, since they'd fail whatever the edit did to them. `--full` prints every change of every request.

Your dev server can keep running. If something is connected to the database, it's copied with `pg_dump` from PostgreSQL's container, or from your machine if it doesn't run in Docker. MySQL and MariaDB are always copied with their own tools, and [a server in memory](settings.md#mysql-and-mariadb) makes that a lot faster.

## What caused a change

If the edit has several parts, more versions run after the check, two at a time, each without some of the parts. A change that's gone in one of them comes from the parts that are missing there. The search ends after 16 versions or a minute. If that's too short, or a version doesn't start without some of the parts, the report says `because of one or more of` and lists what's left.

If the new version doesn't start at all, it looks for the edit that broke it in the same way.

## Changes you want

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

## Requests that got slower

Some edits change neither the answer nor the SQL. In the RealWorld API I raised the cost of the password hash from 10 to 13, and the report ended with this:

```
Slower than before:
  POST /api/users: 97 ms -> 397 ms
  POST /api/users/login: 52 ms -> 357 ms
```

## Lines your requests don't reach

"0 changed" doesn't mean much if no request gets to the edit. In Java, Python and Node projects those lines are listed below the report. Here I changed the oldest age of a pet in Petclinic from 50 years to 30:

```
0 of 52 requests changed

No request ran these edited lines:
  src/main/java/org/springframework/samples/petclinic/rest/validation/PetAgeValidator.java:30: "Birth date cannot be older than 30 years"
```

Add a request that gets there, here one with an older pet, and run it again. [settings.md](settings.md#edited-lines-that-didnt-run) has the details.

## Requests that already failed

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

## Which commit did it

```sh
backend-checker find v1.2
```

This goes through the commits after `v1.2` and prints the ones that changed something, each with its changes. Edits you haven't committed count as the last one. It doesn't run every commit: if two versions behave the same, it skips the ones in between.

## Limitations

- It only sees what your requests touch. If an edit breaks an endpoint you don't send anything to, the output doesn't change. The same goes for input you never send, such as a text that's too long.
- A request that already fails in the old version can't show what an edit does to the code after that point. It's listed, unless its `status` says that it's meant to fail.
- A query that's only slow with a lot of data stays fast on a small development database.
- Written files are only compared in Node and Python, and only if the app writes them itself and not with a native library such as Sharp. Emails and calls to other services are compared in Java, Node and Python.
- Queries that come long after their answer are only compared by how often they're sent, not by the values in them. If a scheduled job sends the same query, it's only listed when it's new or gone.
- If an edit removes a query that only came more than a second after the last request, the check can miss that. If another query changed too, it watches for 5 seconds.
- After three requests that never get an answer, the rest aren't sent. The report says how many are missing.
- Recording leaves out uploads, WebSockets, streams and Next.js server actions. If your login is a server action, [set its cookie yourself](settings.md#recording). A CSRF token that goes from a cookie into a header isn't updated, so those requests get a 403.
- Three copies of the app run at once, two of the old version and one of the new.
- Only PostgreSQL, MySQL, MariaDB and SQLite are copied, and one database per project. A check stops if it finds the address of another one, such as MongoDB, unless you [allow it](settings.md#app) to change that one. An address that's written in the code isn't found.
- Pulling or switching branches looks like one big edit to the automatic checks.
- Emails and calls to other services are only held back [in Java, Node and Python](settings.md#calls-to-other-services). In other languages a check really sends them, at least three times. Point email and payment settings at something harmless in `env` there.
- A list that the app returns in random order, such as a Java `Set`, isn't reported if any request got it in two orders from the old version. If that list is in only one or two answers, it can still show up as a change, and get an edit as its cause that has nothing to do with it.
- `find` runs the versions one after another, so a scheduled job can land in only one of them and show up as a change.
