// Writes the licenses of every package that is part of the program. Whoever
// passes on a built program has to pass these on with it.
//
//     node tools/licenses.mjs x86_64-unknown-linux-gnu > LICENSES.txt
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const target = process.argv[2];
if (!target) {
  console.error("name the target of the program, such as x86_64-unknown-linux-gnu");
  process.exit(2);
}

const asked = ["metadata", "--locked", "--format-version", "1", "--filter-platform", target];
const { packages, resolve } = JSON.parse(execFileSync("cargo", asked, { cwd: root, maxBuffer: 1 << 28 }));
const uses = new Map(resolve.nodes.map((node) => [node.id, node.deps]));

// What the program needs to run. Tools of the build and of tests are not in it.
const inside = new Set();
const next = [resolve.root];
while (next.length > 0) {
  const id = next.pop();
  if (inside.has(id)) continue;
  inside.add(id);
  for (const { pkg, dep_kinds } of uses.get(id)) {
    if (dep_kinds.some(({ kind }) => kind === null)) next.push(pkg);
  }
}
inside.delete(resolve.root);

const others = packages.filter(({ id }) => inside.has(id));
others.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
const texts = new Map();
const without = [];
for (const one of others) {
  const title = `${one.name} ${one.version}`;
  const folder = path.dirname(one.manifest_path);
  const files = readdirSync(folder, { withFileTypes: true })
    .filter((file) => file.isFile() && /^(licen[cs]e|unlicense|copying|copyright|notice)/i.test(file.name))
    .map((file) => file.name)
    .sort();
  if (files.length === 0) {
    // All that its package says is who wrote it and which license it chose.
    if (!/\bMIT\b/.test(one.license ?? "")) {
      throw new Error(`${title} has no license text and is not under MIT: ${one.license}`);
    }
    const authors = one.authors.join(", ") || "its authors";
    without.push(`${title}\n  by ${authors}\n  ${one.license}\n  ${one.repository ?? ""}`.trimEnd());
  }
  for (const file of files) {
    const text = readFileSync(path.join(folder, file), "utf8").replaceAll("\r\n", "\n").trim();
    texts.set(text, [...(texts.get(text) ?? []), title]);
  }
}

// The terms of the MIT License, without the line that names an owner.
const own = readFileSync(path.join(root, "LICENSE"), "utf8").replaceAll("\r\n", "\n").trim();
const terms = own.slice(own.indexOf("Permission is hereby granted"));
if (!terms.startsWith("Permission")) throw new Error("LICENSE is not the MIT License");

const line = "=".repeat(78);
const parts = [
  `Browser Transport for ${target}`,
  own,
  `It contains ${others.length} packages by others and the Rust standard library, which is under MIT or
Apache-2.0 (https://github.com/rust-lang/rust). Their licenses follow.`,
];
if (without.length > 0) {
  parts.push(`${line}\nThese packages bring no text. They are used under the MIT License:\n\n` +
    `${without.join("\n")}\n${line}`, terms);
}
for (const [text, titles] of texts) parts.push(`${line}\n${titles.join("\n")}\n${line}`, text);
process.stdout.write(`${parts.join("\n\n")}\n`);
