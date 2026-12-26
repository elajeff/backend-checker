// Node runs this before the app, because NODE_OPTIONS has it as `--require`. It sends connections to
// other computers to the check, which holds emails, payments and so on back.
"use strict";

const fs = require("fs");
const net = require("net");
const path = require("path");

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
