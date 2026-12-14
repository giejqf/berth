// Bundle the sidecar into dist/sidecar.mjs for Berth.app/Contents/Resources/sidecar/.
//
// The Claude Agent SDK and the Claude Code binary it runs are Anthropic's and
// not open source, so the bundle leaves them out (ADR 0029). It loads the SDK
// from `claude-agent-sdk/` beside itself, where the app installs it from npm;
// dist/claude-agent-sdk.json names the exact packages, with the lockfile's
// checksums. Run from the workspace, it falls back to sidecar/node_modules.
//
// Pi (ADR 0033) is left out too, and installed on first use: dist/pi.json
// lists every package pi/package-lock.json pins, with its checksum. So is
// Codex (ADR 0038): dist/codex.json names the native package for each Mac
// CPU of the version package.json pins, with pnpm-lock.yaml's checksum.

import { createHash } from "node:crypto";
import { readFileSync, writeFileSync, mkdirSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const SDK = "@anthropic-ai/claude-agent-sdk";
const PI = "@mariozechner/pi-coding-agent";
const CODEX = "@openai/codex";

const root = dirname(fileURLToPath(import.meta.url));
const dist = join(root, "dist");
rmSync(dist, { recursive: true, force: true });
mkdirSync(dist, { recursive: true });

const version = JSON.parse(readFileSync(join(root, "package.json"), "utf8")).dependencies[SDK];
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error(`${SDK} must be pinned to an exact version, not ${version}`);
const exports = Object.keys(await import(SDK)).filter((name) => name !== "default");

// Every import of the SDK becomes this module: the installed copy's exports.
const shim = `
import { existsSync } from "node:fs";
const installed = new URL("./claude-agent-sdk/sdk.mjs", import.meta.url);
let sdk;
if (existsSync(installed)) sdk = await import(installed.href);
else {
  try {
    sdk = await import(${JSON.stringify(SDK)});
  } catch (e) {
    throw new Error(\`The Claude Agent SDK isn't installed at \${installed.pathname}: Berth installs it there from npm.\`, { cause: e });
  }
}
export const { ${exports.join(", ")} } = sdk;
`;

await build({
  entryPoints: [join(root, "src/index.ts")],
  outfile: join(dist, "sidecar.mjs"),
  bundle: true,
  platform: "node",
  target: "node22",
  format: "esm",
  sourcemap: "linked",
  legalComments: "linked",
  // Loaded from where the app installs it (sidecar/src/pi-load.ts).
  external: [PI],
  // CommonJS dependencies (pino) need `require` inside an ESM bundle.
  banner: { js: "import { createRequire as __berthRequire } from 'node:module'; const require = __berthRequire(import.meta.url);" },
  plugins: [
    {
      name: "claude-agent-sdk",
      setup(b) {
        b.onResolve({ filter: /^@anthropic-ai\/claude-agent-sdk$/ }, (args) =>
          args.namespace === "berth" ? { path: SDK, external: true } : { path: "claude-agent-sdk", namespace: "berth" },
        );
        b.onLoad({ filter: /.*/, namespace: "berth" }, () => ({ contents: shim, loader: "js", resolveDir: root }));
      },
    },
  ],
});

// What the app downloads: the SDK, and the Claude Code for each Mac CPU.
const lock = readFileSync(join(root, "pnpm-lock.yaml"), "utf8");
function pkg(name) {
  const key = `${name}@${version}`.replace(/[.*+?^${}()|[\]\\/]/g, "\\$&");
  const m = lock.match(new RegExp(`\\n  '?${key}'?:\\n    resolution: \\{integrity: sha512-([A-Za-z0-9+/=]+)\\}`));
  if (!m) throw new Error(`pnpm-lock.yaml has no sha512 for ${name}@${version}`);
  return {
    name,
    url: `https://registry.npmjs.org/${name}/-/${name.split("/")[1]}-${version}.tgz`,
    sha512: Buffer.from(m[1], "base64").toString("hex"),
  };
}
const manifest = {
  version,
  sdk: pkg(SDK),
  claude: { aarch64: pkg(`${SDK}-darwin-arm64`), x86_64: pkg(`${SDK}-darwin-x64`) },
};
writeFileSync(join(dist, "claude-agent-sdk.json"), `${JSON.stringify(manifest, null, 2)}\n`);

// Bootstrap needs to verify Node itself before it can read JSON. Each row
// is CPU, install directory, SHA-512 and npm URL. Only the remote host
// downloads these packages. The first line identifies the complete helper.
const nodeVersion = "22.24.0";
const nodeHashes = {
  x64: "bd960f941dc8bede095da8f8fc9c90cb714e80bf01ac4c04a0d3218c3039360cdf92eba862adda948e358ea7403233976d3a7551ce262ed914e1824579590a23",
  arm64: "f909eb171c3d051d7fb9c66a633d2f0e1813277b701ba342d30df3cce55175e26f486804d3db7e1564734f3d8844bd9e354918c76d96168036f032aa7bd98b1e",
};
const runtime = [`all claude-agent-sdk ${manifest.sdk.sha512} ${manifest.sdk.url}`];
for (const [cpu, hash] of Object.entries(nodeHashes)) {
  const claude = pkg(`${SDK}-linux-${cpu}`);
  runtime.push(`${cpu} claude-code ${claude.sha512} ${claude.url}`);
  runtime.push(`${cpu} node ${hash} https://registry.npmjs.org/node-linux-${cpu}/-/node-linux-${cpu}-${nodeVersion}.tgz`);
}
// What the app downloads for Pi: every package the lockfile installs, where
// it goes, and its checksum. Include platform-specific packages for each target (the
// clipboard's binaries; not koffi, which Pi's terminal UI alone uses). The
// app skips a package built for the other CPU.
const piDir = join(root, "pi");
const piVersion = JSON.parse(readFileSync(join(piDir, "package.json"), "utf8")).dependencies[PI];
const devPi = JSON.parse(readFileSync(join(root, "package.json"), "utf8")).devDependencies[PI];
if (piVersion !== devPi) throw new Error(`pi/package.json pins ${PI} ${piVersion}, package.json ${devPi}: bump them together`);
const piLock = JSON.parse(readFileSync(join(piDir, "package-lock.json"), "utf8"));
const CPU = { arm64: "aarch64", x64: "x86_64" };
const piPackages = [];
const sshPackages = [];
for (const [path, p] of Object.entries(piLock.packages)) {
  if (!path || p.link || p.dev) continue;
  const macos = p.os?.includes("darwin");
  const linux = p.os?.includes("linux") && p.libc?.includes("glibc");
  if ((p.os || p.optional) && !macos && !linux) continue;
  const integrity = /^sha512-([A-Za-z0-9+/=]+)$/.exec(p.integrity ?? "");
  if (!integrity || !p.resolved?.startsWith("https://registry.npmjs.org/")) {
    throw new Error(`pi/package-lock.json: ${path} has no npm tarball with a sha512`);
  }
  const cpus = (p.cpu ?? []).map((c) => CPU[c]).filter(Boolean);
  if (p.cpu && cpus.length === 0) continue;
  const sha512 = Buffer.from(integrity[1], "base64").toString("hex");
  if (!macos) {
    if (!/^node_modules\/[a-zA-Z0-9@_.+/-]+$/.test(path) || path.includes("..")) throw new Error(`invalid Pi package path ${path}`);
    for (const cpu of cpus.length ? cpus : ["all"]) {
      sshPackages.push(`${cpu} ${path} ${sha512} ${p.resolved}`);
    }
  }
  if (linux) continue;
  piPackages.push({
    path,
    url: p.resolved,
    sha512,
    ...(cpus.length ? { cpu: cpus } : {}),
  });
}
const piManifest = { version: piVersion, entry: `node_modules/${PI}/dist/index.js`, packages: piPackages };
writeFileSync(join(dist, "pi.json"), `${JSON.stringify(piManifest, null, 2)}\n`);

// An SSH host downloads Pi only when a Pi session starts. The package
// digest lets multiple Berth builds share one verified installation.
const sshPi = sshPackages.join("\n") + "\n";
const piDigest = createHash("sha256").update(sshPi).digest("hex");
writeFileSync(join(dist, "ssh-pi"), `${piDigest}\n${sshPi}`);
const helper = createHash("sha256").update(piDigest).update(runtime.join("\n")).update(readFileSync(join(dist, "sidecar.mjs")));
for (const file of ["ssh/install.sh", "ssh/install-pi.sh", "ssh/helper.sh", "worktree/slot.sh"]) {
  helper.update(readFileSync(join(root, "../slots/examples", file)));
}
writeFileSync(join(dist, "ssh-runtime"), [helper.digest("hex"), ...runtime, ""].join("\n"));

// What the app downloads for Codex: its native package for each Mac CPU
// (npm publishes them as versions of the same package), unpacked where the
// npm wrapper would find it. `{target}` in the entry is the CPU's Rust target.
const codexVersion = JSON.parse(readFileSync(join(root, "package.json"), "utf8")).devDependencies[CODEX];
if (!/^\d+\.\d+\.\d+$/.test(codexVersion)) throw new Error(`${CODEX} must be pinned to an exact version, not ${codexVersion}`);
function codexPackage(platform, cpu) {
  const v = `${codexVersion}-${platform}`;
  const key = `${CODEX}@${v}`.replace(/[.*+?^${}()|[\]\\/]/g, "\\$&");
  const m = lock.match(new RegExp(`\\n  '?${key}'?:\\n    resolution: \\{integrity: sha512-([A-Za-z0-9+/=]+)\\}`));
  if (!m) throw new Error(`pnpm-lock.yaml has no sha512 for ${CODEX}@${v}`);
  return {
    path: `node_modules/${CODEX}`,
    url: `https://registry.npmjs.org/${CODEX}/-/codex-${v}.tgz`,
    sha512: Buffer.from(m[1], "base64").toString("hex"),
    cpu: [cpu],
  };
}
const codexManifest = {
  version: codexVersion,
  entry: `node_modules/${CODEX}/vendor/{target}/bin/codex`,
  packages: [codexPackage("darwin-arm64", "aarch64"), codexPackage("darwin-x64", "x86_64")],
};
writeFileSync(join(dist, "codex.json"), `${JSON.stringify(codexManifest, null, 2)}\n`);

console.log(
  `built ${join(dist, "sidecar.mjs")} (${SDK} ${version}, ${PI} ${piVersion} in ${piPackages.length} packages and ${CODEX} ${codexVersion}, left out)`,
);
