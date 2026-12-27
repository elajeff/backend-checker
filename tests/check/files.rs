use crate::lines::python;
use crate::*;

/// Answers with the fields and files it gets.
const APP: &str = "\
require('http').createServer(async (request, response) => {
  if (request.url === '/health') return response.end();
  const parts = [];
  for await (const part of request) parts.push(part);
  const form = await new Response(Buffer.concat(parts), { headers: request.headers }).formData();
  const file = form.get('photo');
  const hex = Buffer.from(await file.arrayBuffer()).toString('hex');
  response.end([form.get('title'), file.name, file.type, hex].join(' '));
}).listen(process.env.PORT);
";

#[test]
#[ignore = "needs Node"]
fn uploads_a_file_with_the_other_fields() {
    let request = "[[request]]\nsend = 'POST /photos'\nform = { title = 'A cat' }\nfiles = { photo = 'cat.png' }\n";
    let project = Project::new("files-upload", request, "{}");
    project.start_with("start = 'node app.js'");
    project.write("app.js", APP);
    let output = project.check();
    assert!(printed(&output).contains("cat.png, which isn't there"));

    fs::write(project.0.join("cat.png"), [0, 13, 10, 255]).unwrap();
    project.commit("app");
    project.write("app.js", &APP.replace("join(' ')", "join(', ')"));
    let text = printed(&project.check());
    let change = "\"A cat cat.png image/png 000d0aff\" -> \"A cat, cat.png, image/png, 000d0aff\"";
    assert!(text.contains(change), "{text}");
}

const NODE: &str = "\
import { createWriteStream, renameSync, unlinkSync } from 'fs';
import { writeFile, mkdir } from 'fs/promises';
import { createServer } from 'http';
await mkdir('exports', { recursive: true });
createServer(async (request, response) => {
  if (request.url === '/health') return response.end();
  const name = Math.random();
  await writeFile(`exports/${name}.tmp`, 'draft');
  unlinkSync(`exports/${name}.tmp`);
  const stream = createWriteStream(`${name}.part`);
  stream.end('id;price\\n1;100\\n', () => {
    renameSync(`${name}.part`, `exports/${name}.csv`);
    response.end();
  });
}).listen(process.env.PORT);
";

const PYTHON: &str = "\
import http.server, os, random, tempfile
os.makedirs('exports', exist_ok=True)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != '/health':
            with tempfile.NamedTemporaryFile('w') as file:
                file.write('draft')
            name = random.random()
            with open(f'{name}.part', 'w') as file:
                file.write('id;price\\n1;100\\n')
            os.replace(f'{name}.part', f'exports/{name}.csv')
        self.send_response(200)
        self.end_headers()
http.server.HTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
";

#[test]
#[ignore = "needs Node and Python"]
fn compares_the_files_an_app_writes() {
    let request = "[[request]]\nsend = 'GET /export'\n";
    let python = python();
    for (file, app, start) in [
        ("app.mjs", NODE, "node app.mjs".to_string()),
        ("app.py", PYTHON, format!("{python} app.py")),
    ] {
        let project = Project::new(&format!("files-{file}"), request, "{}");
        project.start_with(&format!("start = '{start}'"));
        project.write(file, app);
        project.commit("app");
        let output = project.check();
        assert_eq!(output.status.code(), Some(0), "{}", printed(&output));

        project.write(file, &app.replace("1;100", "1,100"));
        let text = printed(&project.check());
        assert!(
            text.contains("\"1;100\" -> \"1,100\" in write exports/*.csv"),
            "{text}"
        );
        assert!(!text.contains(".tmp") && !text.contains(".part"), "{text}");
    }
}
