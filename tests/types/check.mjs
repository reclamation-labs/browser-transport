// Checks the types of the client with TypeScript:
//
//     node tests/types/check.mjs path/to/typescript/lib/tsc.js
//
// The module itself, against its own comments; that it is what its `.d.ts`
// says; and a page that uses it.
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const client = path.resolve(here, "../../client");
const compiler = path.resolve(process.argv[2] ?? "");
const folder = mkdtempSync(path.join(os.tmpdir(), "browser-transport-types-"));
const usual = ["--noEmit", "--strict", "--target", "esnext", "--module", "nodenext", "--pretty", "false"];

function check(what, ...rest) {
  const { status, stdout, error } = spawnSync(process.execPath, [compiler, ...usual, ...rest], { encoding: "utf8" });
  if (error || status !== 0) {
    console.error(`${what}:\n${error ?? stdout}`);
    process.exitCode = 1;
  } else {
    console.log(`${what}: right`);
  }
}

try {
  writeFileSync(path.join(folder, "package.json"), '{ "type": "module" }');
  copyFileSync(path.join(client, "browser-transport.d.ts"), path.join(folder, "browser-transport.d.ts"));
  // Under another name, so that the compiler reads it and not the types beside it.
  copyFileSync(path.join(client, "browser-transport.js"), path.join(folder, "module.js"));
  writeFileSync(path.join(folder, "same.ts"), [
    'import * as module from "./module.js";',
    'import type * as told from "./browser-transport.js";',
    "export const connect: typeof told.connect = module.connect;",
    "export const Code: typeof told.Code = module.Code;",
    "export const failed = (error: module.ConnectError): told.ConnectError => error;",
  ].join("\n"));
  const js = ["--allowJs", "--checkJs"];
  check("the module and its types", ...js, path.join(folder, "same.ts"));
  check("a page that uses it", path.join(here, "use.ts"));
} finally {
  rmSync(folder, { recursive: true, force: true });
}
