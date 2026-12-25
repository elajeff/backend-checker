// Node runs this before the app, because NODE_OPTIONS has it as `--require`. It puts a breakpoint
// on every statement and call in the edited lines. The condition of each notes that it ran and is
// never true, so nothing stops.
"use strict";

const fs = require("fs");
const path = require("path");
const { Session } = require("inspector");
const { fileURLToPath } = require("url");

const given = JSON.parse(fs.readFileSync(path.join(__dirname, "node.json"), "utf8"));
const root = fs.realpathSync(given.root);
// The app could replace it, as some tests do.
const { appendFileSync } = fs;
const session = new Session();

function plain(file) {
  const full = path.resolve(root, file);
  return process.platform === "win32" ? full.toLowerCase() : full;
}

const edited = new Map();
for (const [name, lines] of Object.entries(given.files)) edited.set(plain(name), { name, lines });

function note(what, name, place) {
  // The app is stopped without a chance to write anything at the end.
  appendFileSync(path.join(__dirname, "notes"), `${what}\t${place}\t${name}\n`);
}

/** The answer is there right away, since it's the same thread. */
function ask(method, params) {
  let answer;
  session.post(method, params, (error, result) => {
    if (error) throw new Error(error.message);
    answer = result;
  });
  return answer;
}

/** A path in a source map that's in `folder`. */
function sourceFile(source, folder) {
  // webpack's are in the folder it was started in, such as `webpack://app/./src/notes.ts`.
  const inRoot = /^webpack:\/\/[^/]*\/(.*)/.exec(source);
  if (inRoot) return plain(inRoot[1]);
  if (source.startsWith("file:")) return plain(fileURLToPath(source));
  // Next.js has folders such as `[id]`, and writes them as `%5Bid%5D`.
  const name = source.replace(/(%[\da-f]{2})+/gi, decodeURIComponent);
  return plain(path.resolve(folder, name));
}

/** Where each part of the generated code comes from, in the order of the generated code. `from` is
 * where the code starts that the map is for. */
function decode(map, folder, from = { line: 0, column: 0 }) {
  if (map.sections) return map.sections.flatMap(({ map, offset }) => decode(map, folder, offset));
  const { mappings, sources } = map;
  const digits = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  const files = sources.map((source) => sourceFile(source || "", path.resolve(folder, map.sourceRoot || "")));
  // Or what's before the first part would belong to the map before this one.
  const parts = [{ lineNumber: from.line, columnNumber: from.column }];
  let [source, line, column] = [0, 0, 0];
  mappings.split(";").forEach((texts, index) => {
    const lineNumber = from.line + index;
    let columnNumber = index ? 0 : from.column;
    for (const text of texts.split(",").filter(Boolean)) {
      const numbers = [];
      let [value, shift] = [0, 0];
      for (const letter of text) {
        const digit = digits.indexOf(letter);
        value += (digit & 31) << shift;
        shift += 5;
        if (digit < 32) {
          numbers.push(value & 1 ? -(value >> 1) : value >> 1);
          [value, shift] = [0, 0];
        }
      }
      columnNumber += numbers[0];
      const part = { lineNumber, columnNumber };
      // Without the others it's code that the build tool has added.
      if (numbers.length > 1) {
        source += numbers[1];
        line += numbers[2];
        column += numbers[3];
        Object.assign(part, { file: files[source], line: line + 1, column });
      }
      parts.push(part);
    }
  });
  return parts;
}

/** The parts of a script that was built from other files. */
function readMap(url, script) {
  const data = /^data:[^,]*,/.exec(url);
  try {
    if (data) {
      const text = url.slice(data[0].length);
      const json = data[0].includes("base64") ? Buffer.from(text, "base64") : decodeURIComponent(text);
      return decode(JSON.parse(json), path.dirname(script));
    }
    const file = path.resolve(path.dirname(script), decodeURIComponent(url));
    return decode(JSON.parse(fs.readFileSync(file, "utf8")), path.dirname(file));
  } catch {
    // Such as a package that names a map and doesn't come with it.
  }
}

/** The last part that starts at the place or before it, in the same line. */
function partAt(parts, { lineNumber, columnNumber }) {
  let [low, high] = [0, parts.length];
  while (low < high) {
    const middle = (low + high) >> 1;
    const part = parts[middle];
    const isAfter = part.lineNumber - lineNumber || part.columnNumber - columnNumber;
    if (isAfter > 0) high = middle;
    else low = middle + 1;
  }
  const part = parts[low - 1];
  return part && part.lineNumber === lineNumber ? part : undefined;
}

/** Every statement and call between two places in a script, or up to its end. */
function findPlaces(start, end) {
  const places = [];
  for (;;) {
    // Node only returns the first 1000. Past the last one, it returns that one again.
    const { locations } = ask("Debugger.getPossibleBreakpoints", end ? { start, end } : { start });
    const next = locations.filter(
      (place) => place.lineNumber > start.lineNumber || place.columnNumber >= start.columnNumber,
    );
    if (!next.length) return places;
    places.push(...next);
    const { lineNumber, columnNumber } = next[next.length - 1];
    start = { ...start, lineNumber, columnNumber: columnNumber + 1 };
  }
}

function follow({ scriptId, url, sourceMapURL, endLine }) {
  if (!url.startsWith("file:") && !path.isAbsolute(url)) return;
  const script = url.startsWith("file:") ? fileURLToPath(url) : url;
  if (script.includes(`${path.sep}node_modules${path.sep}`)) return;
  const map = sourceMapURL && readMap(sourceMapURL, script);
  const files = new Set(map ? map.map((part) => part.file) : [plain(script)]);
  const wanted = [...files].filter((file) => edited.has(file));
  if (!wanted.length) return;

  const { scriptSource } = ask("Debugger.getScriptSource", { scriptId });
  for (const file of wanted) {
    const { name, lines } = edited.get(file);
    // Without a map it's what Node runs, where it has replaced types with spaces.
    const source = map ? fs.readFileSync(path.join(root, name), "utf8") : scriptSource;
    const texts = source.split("\n").map((text) => text.trimEnd());
    const own = map && map.filter((part) => part.file === file);
    if (own && isRewritten(own, texts, scriptSource.split("\n"))) continue;
    // A bundle has far more code than this file.
    const [first, last] = own ? [own[0], own[own.length - 1]] : [{ lineNumber: 0, columnNumber: 0 }];
    const start = { scriptId, lineNumber: first.lineNumber, columnNumber: first.columnNumber };
    const isToEnd = !last || last.lineNumber >= endLine;
    const end = isToEnd ? undefined : { scriptId, lineNumber: last.lineNumber + 1, columnNumber: 0 };
    const code = own && new Set(own.map((part) => part.line));
    /** The places in each line of the source. */
    const places = new Map();
    for (const place of findPlaces(start, end)) {
      // The end of a function, which has no code of its own.
      if (place.type === "return") continue;
      const direct = { file, line: place.lineNumber + 1, column: place.columnNumber };
      const from = map ? partAt(map, place) : direct;
      if (!from || from.file !== file) continue;
      if (!places.has(from.line)) places.set(from.line, []);
      places.get(from.line).push({ place, column: from.column });
    }
    for (const line of lines) {
      const text = (texts[line - 1] || "").trim();
      const isCode = /\w/.test(text) && !/^(\/\/|\/?\*)/.test(text) && (!code || code.has(line));
      if (!isCode) continue;
      const found = places.get(line) || around(line, texts, places);
      for (const { place, column } of found) watch(place, name, `${line}:${column}`);
    }
    note("loaded", name, 0);
  }
}

/** Whether the build has joined statements, such as `if (a) b = 1` to `a && (b = 1)`. Then a branch
 * has no place of its own, and would count as run. */
function isRewritten(parts, texts, built) {
  const lines = new Set(parts.map((part) => part.line));
  const kept = new Set();
  for (const { line, column, lineNumber, columnNumber } of parts) {
    const word = /^(if|return)\b/.exec(texts[line - 1].slice(column, column + 7));
    // esbuild's maps point at the spaces before it.
    const after = built[lineNumber].slice(columnNumber).trimStart();
    if (word && after.startsWith(word[0])) kept.add(line);
  }
  return [...lines].some((line) => /^\s*(if|return)\b/.test(texts[line - 1]) && !kept.has(line));
}

/** Where to look for a line that has no place of its own. */
function around(line, texts, places) {
  const inside = () => {
    const after = [...places.keys()].filter((other) => other > line);
    return after.length ? places.get(Math.min(...after)).slice(0, 1) : [];
  };
  const text = (line) => texts[line - 1];
  // The start of a function or a branch counts as run if what's in it ran.
  if (/\)[^()]*\{$|\($|^\s*(\} ?)?(else|try|finally|case|default|do)\b/.test(text(line))) return inside();
  // In a long statement it's the line that this one is indented under.
  let indent = text(line).search(/\S/);
  for (let above = line - 1; above > 0 && indent > 0; above--) {
    const start = text(above).search(/\S/);
    if (start < 0 || start >= indent) continue;
    if (places.has(above)) return places.get(above).slice(-1);
    // One of the parameters of a function.
    if (text(above).endsWith("(")) return inside();
    indent = start;
  }
  return [];
}

const watched = new Map();

function watch({ scriptId, lineNumber, columnNumber }, name, place) {
  note("code", name, place);
  const key = `${scriptId}:${lineNumber}:${columnNumber}`;
  if (!watched.has(key)) {
    const location = { scriptId, lineNumber, columnNumber };
    const condition = `globalThis[Symbol.for("backend-checker")]("${key}")`;
    const { breakpointId } = ask("Debugger.setBreakpoint", { location, condition });
    watched.set(key, { breakpointId, places: [] });
  }
  watched.get(key).places.push([name, place]);
}

function onRun(key) {
  const { breakpointId, places } = watched.get(key);
  // Once is enough, and it keeps loops fast.
  ask("Debugger.removeBreakpoint", { breakpointId });
  for (const [name, place] of places) note("ran", name, place);
  return false;
}

Object.defineProperty(globalThis, Symbol.for("backend-checker"), { value: onRun });
session.connect();
session.on("Debugger.scriptParsed", ({ params }) => {
  try {
    follow(params);
  } catch {
    // The app has to go on. The file isn't noted as loaded then.
  }
});
session.post("Debugger.enable");
