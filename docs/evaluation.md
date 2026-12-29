# How well it works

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
