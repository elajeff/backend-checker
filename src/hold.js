// Node runs this before the app, because NODE_OPTIONS has it as `--require`. It sends connections to
// other computers to the check, which holds emails, payments and so on back. It also writes down
// which files the app changes.
"use strict";

const fs = require("fs");
const net = require("net");
const { syncBuiltinESMExports } = require("module");
const path = require("path");
const { fileURLToPath } = require("url");

const { elsewhere, anywhereInNode: anywhere } = JSON.parse(fs.readFileSync(path.join(__dirname, "outside.json"), "utf8"));
const { connect } = net.Socket.prototype;

function isHere(host) {
  const name = String(host || "localhost").toLowerCase();
  return /^(localhost|.*\.localhost|(::ffff:)?127\..*|0\.0\.0\.0|::1?)$/.test(name);
}

// Every client ends up here, also `fetch` and the ones that encrypt.
net.Socket.prototype.connect = function (...args) {
  // Node itself passes the options and the callback in one list.
  const [first, ...rest] = Array.isArray(args[0]) ? args[0] : args;
  const isObject = first !== null && typeof first === "object";
  const options = isObject ? first : { port: first, host: typeof rest[0] === "string" ? rest[0] : undefined };
  const port = anywhere[options.port] || (!isHere(options.host) && elsewhere[options.port]);
  if (options.path || !port) return connect.apply(this, args);
  const { lookup, localAddress, family, ...others } = options;
  const done = rest.find((value) => typeof value === "function");
  return connect.call(this, { ...others, host: "127.0.0.1", port }, done);
};

const { appendFileSync } = fs;

function note(what, file) {
  if (file instanceof URL) file = fileURLToPath(file);
  if (Buffer.isBuffer(file)) file = String(file);
  // It can also be one that's open already.
  if (typeof file !== "string") return;
  const full = path.resolve(file);
  if (!full.startsWith(__dirname)) appendFileSync(path.join(__dirname, "notes"), `${what}\t\t${full}\n`);
}

const writes = (flags) => (typeof flags === "number" ? (flags & 3) !== 0 : /[wa+]/.test(flags || "r"));
const wrote = (file) => note("wrote", file);
const copied = (from, to) => note("wrote", to);
const removed = (file) => note("removed", file);
const moved = (from, to) => {
  note("removed", from);
  note("wrote", to);
};
const calls = {
  open: (file, flags) => writes(flags) && wrote(file),
  writeFile: wrote,
  appendFile: wrote,
  copyFile: copied,
  rename: moved,
  unlink: removed,
  rm: removed,
};
for (const [name, tell] of Object.entries(calls)) {
  for (const [owner, key] of [[fs, name], [fs, `${name}Sync`], [fs.promises, name]]) {
    const call = owner[key];
    owner[key] = function (...args) {
      tell(...args);
      return call.apply(this, args);
    };
  }
}
// For `import { writeFile } from "fs"`.
syncBuiltinESMExports();
