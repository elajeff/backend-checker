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
