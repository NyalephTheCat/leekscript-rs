// Node smoke test of the WASM package against the golden responses of leekscript-json.
//
//   cargo build --release --target wasm32-unknown-unknown -p leekscript-wasm
//   wasm-bindgen --target nodejs --out-dir <pkg> target/wasm32-unknown-unknown/release/leekscript_wasm.wasm
//   node crates/leekscript-wasm/tests/node/smoke.mjs <pkg>
//
// (or `wasm-pack build --target nodejs crates/leekscript-wasm` and pass its `pkg` directory)

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const pkg = process.argv[2];
if (!pkg) {
  console.error("usage: node smoke.mjs <wasm-bindgen nodejs output dir>");
  process.exit(2);
}
const require = createRequire(import.meta.url);
const ls = require(path.resolve(pkg, "leekscript_wasm.js"));

const here = path.dirname(fileURLToPath(import.meta.url));
const golden = path.resolve(here, "../../../leekscript-json/tests/golden");
const cases = JSON.parse(readFileSync(path.join(golden, "cases.json"), "utf8"));
const expected = JSON.parse(readFileSync(path.join(golden, "expected.json"), "utf8"));

function evaluate(c) {
  if (c.method === "ai") {
    let ai;
    try {
      ai = new ls.Ai(c.request);
    } catch (e) {
      // A program that does not compile throws; its diagnostics are in the check response.
      return { ok: { check: ls.check(c.request), turns: [] }, threw: e.message };
    }
    return { ok: { check: ai.diagnostics, turns: c.turns.map((b) => ai.runTurn(b)) } };
  }
  try {
    return { ok: ls[c.method](c.request) };
  } catch (e) {
    return { error: e.message };
  }
}

let n = 0;
for (const c of cases) {
  const got = evaluate(c);
  const want = expected[c.name];
  if (want.error) {
    assert.ok(got.error, `${c.name}: expected an error`);
    assert.ok(got.error.includes(want.error.message), `${c.name}: ${got.error}`);
  } else if (c.method === "ai" && !want.ok.check.ok) {
    assert.ok(got.threw, `${c.name}: expected the constructor to throw`);
    // The check request has no AI options: compare the diagnostics only.
    assert.deepEqual(got.ok.check.diagnostics, want.ok.check.diagnostics, c.name);
  } else {
    assert.deepEqual(got.ok, want.ok, c.name);
  }
  n++;
}
assert.equal(typeof ls.version(), "string");
console.log(`leekscript-wasm: ${n} golden cases ok (version ${ls.version()})`);
