use std::fs;

use crate::database::add_database;
use crate::*;

#[test]
#[ignore = "needs Node 18 and TEST_DATABASE_URL"]
fn writes_the_settings_of_a_node_app() {
    let project = Project::new("init", "", "{}");
    let mut postgres = add_database(&project, "bc_init");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    let url = std::env::var("TEST_DATABASE_URL").unwrap() + "/bc_init";
    let addresses = format!(
        "A_URL=postgresql://a@localhost/other\nDATABASE_URL=\"{url}?schema=public\"\nDIRECT_URL={url}\n"
    );
    project.write(".env", &addresses);
    project.write(".gitignore", ".env\n");
    project.write(
        "package.json",
        r#"{ "scripts": { "build": "node build.js", "start": "node built.js" } }"#,
    );
    project.write(
        "build.js",
        "require('fs').copyFileSync('app.js', 'built.js')",
    );
    // Stops if one of the addresses isn't the one of its own copy.
    project.write(
        "app.js",
        r#"
        const { DATABASE_URL, DIRECT_URL } = process.env;
        const isCopy = (url) => url.includes('bc_init_backend_checker');
        if (!isCopy(DATABASE_URL) || !isCopy(DIRECT_URL)) process.exit(1);
        require('fs').accessSync('.env');
        require('http').createServer((request, answer) => {
            answer.statusCode = request.url === '/openapi.json' ? 200 : 404;
            answer.end('{"paths": {}}');
        }).listen(process.env.PORT);
        "#,
    );

    let output = project.run(&["init"]);
    let text = printed(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("It isn't the one in A_URL."), "{text}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let copy = url.rsplit_once('@').unwrap().0.to_string() + "@127.0.0.1:{db_port}/{db_name}";
    assert_eq!(
        settings,
        format!(
            r#"[app]
share = [".env"]
build = "npm run build"
start = "npm run start"
openapi = "/openapi.json"

[app.env]
DATABASE_URL = "{copy}?schema=public"
DIRECT_URL = "{copy}"
PORT = "{{port}}"

[database]
url = "{url}"
"#
        )
    );
    let copies = "SELECT 1 FROM pg_database WHERE datname LIKE 'bc_init_%'";
    assert!(postgres.query(copies, &[]).unwrap().is_empty());
}

#[test]
fn names_packages_that_reach_other_services() {
    let project = Project::new("init-services", "", "{}");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    // Neither the script nor the package for the browser sends anything.
    project.write(
        "package.json",
        r#"{
            "main": "none.js",
            "scripts": { "twilio": "twilio login" },
            "dependencies": { "@stripe/stripe-js": "8", "@supabase/ssr": "1", "nodemailer": "7" }
        }"#,
    );
    project.write("requirements.txt", "flask==3.1\nstripe[async]>=13\n");

    let output = project.run(&["init"]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Found @supabase, nodemailer, stripe. "),
        "{text}"
    );
}

#[test]
fn finds_the_variable_with_the_port() {
    let project = Project::new("init-port", "", "{}");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    project.write("package.json", r#"{ "main": "none.js" }"#);
    project.write(".env", "MAIL_PORT=1025\nAPP_PORT=3001\n");

    // The app isn't there, but it writes the file before it says so.
    project.run(&["init"]);
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    assert!(
        settings.ends_with("\n[app.env]\nAPP_PORT = \"{port}\"\n"),
        "{settings}"
    );
}

#[test]
fn finds_an_app_in_a_folder_with_an_accent() {
    let project = Project::new("init-accent", "", "{}");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    fs::create_dir(project.0.join("café")).unwrap();
    project.write("café/main.py", "app = FastAPI()\n");

    // The app doesn't start, but it writes the file before it says so.
    project.run(&["init"]);
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    assert!(settings.contains(" café.main:app "), "{settings}");
}

#[test]
fn builds_so_that_lines_can_be_followed() {
    let project = Project::new("init-build", "", "{}");
    project.write(".gitignore", "node_modules\n");
    fs::create_dir_all(project.0.join("node_modules/next/dist/bin")).unwrap();
    project.write("node_modules/next/dist/bin/next", "--debug-prerender");
    let settings = project.0.join("backend-checker.toml");

    for (script, option) in [
        ("node one.js && next build", " -- --debug-prerender"),
        ("node one.js && tsc -p tsconfig.json", " -- --sourceMap"),
        ("esbuild app.ts --outfile=app.js", " -- --sourcemap"),
        ("tsc && node copy.js", ""),
    ] {
        fs::remove_file(&settings).unwrap();
        let package =
            format!(r#"{{ "scripts": {{ "build": "{script}", "start": "node app.js" }} }}"#);
        project.write("package.json", &package);
        // Nothing here can really build, but it writes the file before it says so.
        project.run(&["init"]);
        let settings = fs::read_to_string(&settings).unwrap();
        let build = format!("\nbuild = \"npm run build{option}\"\n");
        assert!(settings.contains(&build), "{settings}");
    }
}

#[test]
#[ignore = "needs Node"]
fn starts_a_node_app_without_building_it_again() {
    let project = Project::new("init-serve", "", "{}");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    let scripts = r#"{ "build": "node build.js", "start": "node build.js && node dist/main.js" }"#;
    project.write("package.json", &format!("{{ \"scripts\": {scripts} }}"));
    project.write(
        "build.js",
        "const fs = require('fs');
        fs.mkdirSync('dist', { recursive: true });
        fs.writeFileSync('dist/main.js', fs.readFileSync('main.js'));",
    );
    project.write(
        "main.js",
        "require('http').createServer((_, answer) => answer.end()).listen(process.env.PORT)",
    );

    assert!(project.run(&["init"]).status.success());
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let start = "start = \"node dist/main.js\"\n";
    assert!(settings.contains(start), "{settings}");
}

#[test]
fn builds_with_gradle() {
    let project = Project::new("init-gradle", "", "{}");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    project.write(
        "build.gradle",
        "id 'org.springframework.boot' version '3.5.0'",
    );
    // Without a name in `settings.gradle`, Gradle takes the folder's for the jar.
    write_wrapper(&project, ["gradlew.bat", "gradlew"], "build/libs");

    // The jar isn't a real one, so the app doesn't start.
    project.run(&["init"]);
    let jar = project.0.join(".git/backend-checker/a/build/libs/app.jar");
    assert_eq!(fs::read_to_string(jar).unwrap().trim(), "-q bootJar");
}

/// Stands in for a build tool, and writes what it's called with into a jar in `folder`.
fn write_wrapper(project: &Project, [windows, other]: [&str; 2], folder: &str) {
    let to = folder.replace('/', "\\");
    let script = format!("@mkdir {to}\r\n@echo %*> {to}\\a-0.0.1.jar\r\n");
    project.write(windows, &script);
    let script = format!("#!/bin/sh\nmkdir -p {folder}\necho \"$@\" > {folder}/a-0.0.1.jar\n");
    project.write(other, &script);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let can_run = fs::Permissions::from_mode(0o755);
        fs::set_permissions(project.0.join(other), can_run).unwrap();
    }
}

#[test]
fn builds_with_the_maven_wrapper_of_the_folder_above() {
    let project = Project::new("init-maven", "", "{}");
    write_wrapper(&project, ["mvnw.cmd", "mvnw"], "target");
    fs::create_dir(project.0.join("api")).unwrap();
    project.write(
        "api/pom.xml",
        "<artifactId>spring-boot-starter-parent</artifactId>",
    );

    Project(project.0.join("api")).run(&["init"]);
    let jar = project.0.join(".git/backend-checker/a/api/target/app.jar");
    let options = fs::read_to_string(jar).unwrap();
    assert!(options.trim().ends_with(" package"), "{options}");
    let settings = fs::read_to_string(project.0.join("api/backend-checker.toml")).unwrap();
    assert!(settings.contains("start = \"java -jar target/app.jar\"\n"));
}

#[test]
#[ignore = "needs Python"]
fn writes_the_settings_of_a_django_app() {
    let project = Project::new("init-django", "", "{}");
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    fs::create_dir_all(project.0.join("latest/shop")).unwrap();
    let engine = "DATABASES = {'default': {'ENGINE': 'django.db.backends.postgresql'}}\n";
    project.write("latest/shop/settings.py", engine);
    // Answers like `runserver`, so the test doesn't need Django.
    project.write(
        "latest/manage.py",
        "# django.core.management
import sys
from http.server import HTTPServer, SimpleHTTPRequestHandler
assert sys.argv[1] == 'runserver'
HTTPServer(('127.0.0.1', int(sys.argv[2])), SimpleHTTPRequestHandler).serve_forever()
",
    );
    project.git("add .");

    let output = project.run(&["init"]);
    let text = printed(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("latest/shop/settings.py uses PostgreSQL"),
        "{text}"
    );
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    assert_eq!(
        settings,
        "[app]\nstart = \"python latest/manage.py runserver {port} --noreload\"\n"
    );

    // With an address that isn't in a `.env` file.
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    let url = "DATABASES = {'default': env.db('DATABASE_URL')}\n";
    project.write("latest/shop/settings.py", url);
    let output = project.run(&["init"]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("latest/shop/settings.py reads DATABASE_URL, but"),
        "{text}"
    );

    // The same with SQLite.
    fs::remove_file(project.0.join("backend-checker.toml")).unwrap();
    project.write(
        "latest/shop/settings.py",
        &engine.replace("postgresql", "sqlite3"),
    );
    project.write("latest/shop.db", "SQLite format 3\0");
    project.write(
        ".env",
        "DATABASE_URL=sqlite:///./latest/shop.db?timeout=9\n",
    );
    let output = project.run(&["init"]);
    let text = printed(&output);
    assert!(output.status.success(), "{text}");
    let settings = fs::read_to_string(project.0.join("backend-checker.toml")).unwrap();
    let database = "DATABASE_URL = \"sqlite:///{db_file}?timeout=9\"\n\n[database]\nfile = \"latest/shop.db\"\n";
    assert!(settings.ends_with(database), "{settings}");
}

#[test]
fn stops_before_requests_change_a_database_without_a_copy() {
    let routes = r#"{ "GET /health": { "status": 200 }, "GET /items": { "status": 200 } }"#;
    let project = Project::new("no-copy", ITEMS, routes);
    for variables in [
        "SHOP_DB=mysql+pymysql://app:secret@localhost/shop",
        "MONGO_URI=\"mongodb+srv://app:secret@cluster.example.com\"",
        "DATABASE_URL=postgresql://app:secret@localhost/shop",
        "DB_CONNECTION=mysql\nDB_DATABASE=shop",
    ] {
        project.write(".env", variables);
        let output = project.check();
        let text = printed(&output);
        let name = variables.split('=').next().unwrap();
        assert!(text.contains(&format!("the database in {name} ")), "{text}");
        assert!(!text.contains("secret"), "{text}");
        assert_eq!(output.status.code(), Some(2));
    }

    project.write(".env", "TEST_DATABASE_URL=mysql://localhost/test");
    assert_eq!(project.check().status.code(), Some(0));
    project.write(".env", "DATABASE_URL=mysql://localhost/shop");
    project.start_with(&format!(
        "change_data = true\nstart = '\"{}\"'",
        test_app().display()
    ));
    assert_eq!(project.check().status.code(), Some(0));
}
