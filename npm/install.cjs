// Put the native binary where the Node launcher is, so `tg` starts without
// Node. Best effort: the launcher works too, so nothing here may fail an install.
"use strict";

const fs = require("node:fs");
const path = require("node:path");

// Windows needs an .exe there; Yarn and pnpm start bins through a wrapper that
// may already have settled on Node.
const wrapped = /\b(yarn|pnpm)\//.test(process.env.npm_config_user_agent ?? "");
if (process.platform !== "win32" && !wrapped) {
  const target = path.join(__dirname, "bin", "tg");
  const temporary = `${target}.tmp`;
  try {
    const binary = require.resolve(`toguru-cli-${process.platform}-${process.arch}/tg`);
    try {
      fs.linkSync(binary, temporary);
    } catch {
      fs.copyFileSync(binary, temporary);
    }
    fs.chmodSync(temporary, 0o755);
    fs.renameSync(temporary, target);
  } catch {
    fs.rmSync(temporary, { force: true });
  }
}
