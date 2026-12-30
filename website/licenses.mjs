// Writes the licenses of everything that ends up in the client, as it's built for these systems:
// node licenses.mjs <target>...
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";

const targets = process.argv.slice(2);
const cargo = (...args) => execFileSync("cargo", args, { encoding: "utf8", maxBuffer: 1 << 28 });
const metadata = JSON.parse(cargo("metadata", "--format-version=1", "--locked"));

// All that the client needs to run, not what's only for building or testing it.
const tree = ["tree", "--locked", "-p=koeyo-client", "-e=normal", "--prefix=none", "-f={p}"];
const needed = new Set();
for (const target of targets) {
  for (const line of cargo(...tree, `--target=${target}`).split("\n")) {
    needed.add(line.split(" ").slice(0, 2).join(" ").replace(" v", " "));
  }
}
const packages = metadata.packages.filter((p) => needed.has(`${p.name} ${p.version}`));

/** The texts in a package's folder. */
function texts(folder) {
  const found = [];
  for (const name of readdirSync(folder)) {
    const path = join(folder, name);
    if (/^(licen[sc]e|copying|copyright|notice|unlicense)/i.test(name) && statSync(path).isFile()) {
      found.push(readFileSync(path, "utf8").replaceAll("\r\n", "\n").trim());
    }
  }
  return found;
}

const slint = "Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0";
const using = new Map();
const add = (text, what) => using.set(text, [...(using.get(text) ?? []), what]);
const list = [];
const without = [];
for (const p of packages.sort((a, b) => (a.name < b.name ? -1 : 1))) {
  if (p.source === null) continue; // koeyo's own
  const what = `${p.name} ${p.version}`;
  const folder = dirname(p.manifest_path);
  const royaltyFree = join(folder, "LICENSES", "LicenseRef-Slint-Royalty-free-2.0.md");
  const bySlint = p.license?.includes("LicenseRef-Slint-Royalty-free-2.0");
  list.push(`${what}: ${bySlint ? slint : (p.license ?? "see below")}`);
  let own = bySlint && existsSync(royaltyFree) ? [readFileSync(royaltyFree, "utf8").trim()] : texts(folder);
  if (p.name === "aws-lc-sys") own = own.concat(texts(join(folder, "aws-lc")));
  if (own.length === 0) {
    const by = p.authors.length > 0 ? ` by ${p.authors.map((a) => a.replace(/ *<.*>/, "")).join(", ")}` : "";
    without.push(`${what}${by}, ${p.license}: ${p.repository ?? "https://crates.io/crates/" + p.name}`);
  }
  for (const text of new Set(own)) add(text, what);
}

// What the headers that bindings are made from ask to be told, by the system whose koeyo has them.
const headers = [
  ["windows", "encoder/nvenc/sys.rs", "nvEncodeAPI.h"],
  ["linux", "linux/va/sys.rs", "libva's headers"],
  ["linux", "linux/pipewire/sys.rs", "PipeWire's headers"],
];
for (const [system, path, what] of headers) {
  if (!targets.some((target) => target.includes(system))) continue;
  const bindings = readFileSync(new URL(`../screen/src/${path}`, import.meta.url), "utf8");
  const notice = /^\/\/ Copyright (\(c\)|©)[^]*?(?=^(?!\/\/))/m.exec(bindings)[0];
  add(notice.replace(/^\/\/ ?/gm, "").trim(), what);
}

// That of the network that tells voices from noise, whose weights koeyo has.
const network = new URL("../noise/LICENSE-DeepFilterNet", import.meta.url);
add(readFileSync(network, "utf8").replaceAll("\r\n", "\n").trim(), "DeepFilterNet3's weights");

// Those of the grammars, which one of the packages has in it. (A test of the client writes them.)
const grammars = readFileSync(new URL("grammars.txt", import.meta.url), "utf8").replaceAll("\r\n", "\n");

const line = "=".repeat(80);
console.log(`koeyo is made with the following. Their licenses are below.\n\n${list.join("\n")}`);
console.log(`\nThese come without a text of their license:\n\n${without.join("\n")}`);
for (const [text, whose] of using) console.log(`\n${line}\n${whose.join(", ")}\n${line}\n\n${text}`);
console.log(`\n${grammars.trim()}`);
