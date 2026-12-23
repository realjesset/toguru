// The version to release, and writing it everywhere it's kept:
//
//   node npm/version.mjs next        print the first version from package.json's on that has no tag
//   node npm/version.mjs set 1.2.3   write it to package.json, Cargo.toml and Cargo.lock
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const [action, wanted] = process.argv.slice(2);

function replace(file, pattern, version) {
  const target = path.join(root, file);
  const before = readFileSync(target, "utf8");
  if (!pattern.test(before)) throw new Error(`no version found in ${file}`);
  writeFileSync(target, before.replace(pattern, `$1${version}$2`));
}

if (action === "next") {
  const { version } = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
  const tags = new Set(execFileSync("git", ["tag", "--list", "v*"], { cwd: root, encoding: "utf8" }).split("\n"));
  let [major, minor, patch] = version.split(".").map(Number);
  while (tags.has(`v${major}.${minor}.${patch}`)) patch += 1;
  console.log(`${major}.${minor}.${patch}`);
} else if (action === "set" && /^\d+\.\d+\.\d+$/.test(wanted ?? "")) {
  replace("package.json", /("version": ")[^"]+(")/, wanted);
  replace("Cargo.toml", /(^version = ")[^"]+(")/m, wanted);
  replace("Cargo.lock", /(name = "toguru-cli"\r?\nversion = ")[^"]+(")/, wanted);
} else {
  console.error("usage: node npm/version.mjs next | set <x.y.z>");
  process.exit(2);
}
