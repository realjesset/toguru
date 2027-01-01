// Assemble the npm packages from built binaries:
//
//   node npm/pack.mjs <artifacts>    <artifacts>/<rust target>/tg[.exe] → npm/out/<package>
//
// One package per platform holds the binary; `toguru-cli` depends on all of
// them optionally, so npm installs only the one that fits. Publish the platform
// packages first, `toguru-cli` last.
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.dirname(here);
const out = path.join(here, "out");
const artifacts = process.argv[2];
if (!artifacts) {
  console.error("usage: node npm/pack.mjs <artifacts dir>");
  process.exit(2);
}

const NAME = "toguru-cli";
const TARGETS = {
  "aarch64-apple-darwin": ["darwin", "arm64"],
  "x86_64-apple-darwin": ["darwin", "x64"],
  "aarch64-unknown-linux-musl": ["linux", "arm64"],
  "x86_64-unknown-linux-musl": ["linux", "x64"],
  "aarch64-pc-windows-msvc": ["win32", "arm64"],
  "x86_64-pc-windows-msvc": ["win32", "x64"],
};

const { version } = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
const shared = {
  version,
  license: "MIT",
  author: "realjesset <realjesset@users.noreply.github.com>",
  homepage: "https://github.com/realjesset/toguru#readme",
  repository: { type: "git", url: "git+https://github.com/realjesset/toguru.git" },
  bugs: { url: "https://github.com/realjesset/toguru/issues" },
};

function writePackage(manifest, files) {
  const dir = path.join(out, manifest.name);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, "package.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  for (const [name, source, mode = 0o644] of files) {
    mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    copyFileSync(source, path.join(dir, name));
    chmodSync(path.join(dir, name), mode);
  }
  console.log(`${manifest.name}@${version}`);
}

rmSync(out, { recursive: true, force: true });
const optionalDependencies = {};
for (const [target, [os, cpu]] of Object.entries(TARGETS)) {
  const file = os === "win32" ? "tg.exe" : "tg";
  const binary = path.join(artifacts, target, file);
  if (!existsSync(binary)) {
    // Handy for a local try-out; the release must have them all.
    if (process.env.CI) throw new Error(`missing ${binary}`);
    console.warn(`skipping ${target}: no ${binary}`);
    continue;
  }
  const name = `${NAME}-${os}-${cpu}`;
  optionalDependencies[name] = version;
  writePackage({ name, description: `The ${os} ${cpu} binary for ${NAME}.`, ...shared, os: [os], cpu: [cpu] }, [
    [file, binary, 0o755],
    ["LICENSE", path.join(root, "LICENSE")],
  ]);
}

writePackage(
  {
    name: NAME,
    description:
      "toguru — one CLI to swap between multiple Claude Code (Anthropic), Codex (OpenAI) and other CLI accounts.",
    keywords: ["toguru", "toggle", "cli", "claude", "claude-code", "anthropic", "codex", "openai", "account", "switch"],
    ...shared,
    publishConfig: { access: "public" },
    bin: { tg: "bin/tg", toguru: "bin/tg" },
    scripts: { postinstall: "node install.cjs" },
    engines: { node: ">=18" },
    optionalDependencies,
  },
  [
    ["bin/tg", path.join(here, "launcher.cjs"), 0o755],
    ["install.cjs", path.join(here, "install.cjs")],
    ["README.md", path.join(root, "README.md")],
    ["LICENSE", path.join(root, "LICENSE")],
  ],
);
