use std::fs;

use crate::*;

/// Anyone can sign up. Notes belong to a user, and `POST /reports` needs something that the
/// description doesn't say.
const APP: &str = r#"
const text = { type: 'string' };
const body = (...names) => ({ content: { 'application/json': { schema: { $ref: '#/components/schemas/' + names.join('') } } } });
const openapi = {
    components: { schemas: {
        Login: { type: 'object', required: ['email', 'password'], properties: { email: text, password: text, about: text } },
        Note: { type: 'object', required: ['title'], properties: { title: { type: 'string', minLength: 20 }, id: { type: 'string', readOnly: true } } },
    } },
    paths: {
        '/notes/{note_id}': { get: {}, put: { requestBody: body('Note') }, delete: {} },
        '/notes': { get: {}, post: { requestBody: body('Note') } },
        '/reports': { post: { requestBody: body('Note') } },
        '/users': { post: { requestBody: body('Login') } },
        '/login': { post: { requestBody: body('Login') } },
        '/logout': { post: {} },
    },
};
const users = [], notes = [];
require('http').createServer((request, answer) => {
    let text = '';
    request.on('data', part => text += part);
    request.on('end', () => {
        const send = (status, body) => { answer.statusCode = status; answer.end(JSON.stringify(body)); };
        const body = text ? JSON.parse(text) : {}, [, first, id] = request.url.split('/');
        if (first === 'openapi.json') return send(200, openapi);
        if (first === 'users') return send(users.push(body) ? 201 : 500, {});
        if (first === 'login') {
            const index = users.findIndex(user => user.email === body.email && user.password === body.password);
            return index < 0 ? send(401, {}) : send(200, { token: 'token-of-' + index });
        }
        const owner = request.headers.authorization;
        if (!owner) return send(401, {});
        if (first === 'reports') return send(422, { error: 'no such month' });
        if (request.method === 'POST') {
            if (body.title.length < 20) return send(422, {});
            return send(201, notes[notes.push({ id: 'note-' + notes.length, owner, ...body }) - 1]);
        }
        const own = notes.filter(note => note.owner === owner);
        if (!id) return send(200, own);
        const note = own.find(note => note.id === id);
        if (!note) return send(404, {});
        if (request.method === 'PUT') note.title = body.title;
        if (request.method === 'DELETE') notes.splice(notes.indexOf(note), 1);
        send(200, note);
    });
}).listen(process.argv[2]);
"#;

#[test]
#[ignore = "needs Node 18"]
fn writes_requests_for_two_users() {
    let settings = "[app]\nstart = \"node app.js {port}\"\nopenapi = \"/openapi.json\"\n";
    let project = Project::new("routes", settings, "{}");
    project.write("backend-checker.toml", settings);
    project.write("app.js", APP);

    let output = project.run(&["requests"]);
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert!(output.status.success(), "{text}");
    let left_out = "\n  POST /reports: 422 {\"error\":\"no such month\"}\n";
    assert!(text.ends_with(left_out), "{text}");
    let written = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let kept = ["send = ", "as = ", "status = ", "save = "];
    let is_kept = |line: &&str| kept.iter().any(|start| line.starts_with(start));
    let lines: Vec<_> = written.lines().filter(is_kept).collect();
    let expected = r#"send = "POST /users"
send = "POST /users"
send = "POST /login"
save = { ria_token = "token" }
send = "POST /login"
save = { ola_token = "token" }
send = "POST /notes"
as = "ria"
save = { note = "id" }
send = "GET /notes"
as = "ria"
send = "GET /notes"
as = "ola"
send = "GET /notes/{note}"
as = "ria"
send = "GET /notes/{note}"
as = "ola"
status = 404
send = "PUT /notes/{note}"
as = "ola"
status = 404
send = "PUT /notes/{note}"
as = "ria"
send = "DELETE /notes/{note}"
as = "ola"
status = 404
send = "DELETE /notes/{note}"
as = "ria""#;
    assert_eq!(lines.join("\n"), expected);

    project.git("add .");
    project.git("-c user.name=test -c user.email=test@example.com commit --quiet -m app");
    let without_owner = APP.replace("note.owner === owner", "true");
    project.write("app.js", &without_owner);
    let text = String::from_utf8(project.check().stdout).unwrap();
    let start = "GET /notes as ola\n  answer: 0 -> 1 items";
    assert!(text.starts_with(start), "{text}");
    let others = "PUT /notes/{note} as ola\nDELETE /notes/{note} as ola\n  status 404 -> 200\n";
    assert!(text.contains(others), "{text}");
}
