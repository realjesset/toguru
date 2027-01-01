#!/usr/bin/env node
// Starts the native binary. Usually nobody runs this: install.cjs puts the
// binary itself in its place. It remains on Windows, with Yarn and pnpm, and
// where install scripts are turned off, at the cost of a Node start.
"use strict";

const { spawnSync } = require("node:child_process");

const name = `toguru-cli-${process.platform}-${process.arch}`;
let binary;
try {
  binary = require.resolve(`${name}/${process.platform === "win32" ? "tg.exe" : "tg"}`);
} catch {
  console.error(`✖ toguru has no binary for ${process.platform} ${process.arch} (package ${name} isn't installed).`);
  console.error("  ↳ Reinstall without --omit=optional, or build it: cargo install --git https://github.com/realjesset/toguru");
  process.exit(1);
}

// Ctrl-C is for the binary to handle; this process just waits for it.
for (const signal of ["SIGINT", "SIGQUIT"]) {
  if (process.platform !== "win32" || signal === "SIGINT") process.on(signal, () => {});
}
const { status, signal, error } = spawnSync(binary, process.argv.slice(2), { stdio: "inherit" });
if (error) {
  console.error(`✖ Couldn't start ${binary}: ${error.message}`);
}
process.exit(status ?? (signal ? 128 : 1));
