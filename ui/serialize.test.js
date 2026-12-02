import { test } from "node:test";
import assert from "node:assert/strict";
import { serialize, latestOnly, coalesce } from "./serialize.js";

const tick = () => new Promise((r) => setTimeout(r, 0));

function deferred() {
  let resolve, reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test("serialize starts each call only after the previous one settles", async () => {
  const started = [];
  const gates = [deferred(), deferred()];
  const run = serialize((i) => {
    started.push(i);
    return gates[i].promise;
  });

  const a = run(0);
  const b = run(1);
  await tick();
  assert.deepEqual(started, [0]);

  gates[0].resolve("a");
  assert.equal(await a, "a");
  await tick();
  assert.deepEqual(started, [0, 1]);

  gates[1].resolve("b");
  assert.equal(await b, "b");
});

test("serialize keeps going after a rejection and passes it to that caller", async () => {
  const run = serialize(async (x) => {
    if (x === "bad") throw new Error("boom");
    return x;
  });
  const failed = run("bad");
  const next = run("ok");
  await assert.rejects(failed, /boom/);
  assert.equal(await next, "ok");
});

test("latestOnly marks earlier tokens stale once a newer one is taken", () => {
  const seq = latestOnly();
  const first = seq.next();
  assert.equal(seq.isCurrent(first), true);
  const second = seq.next();
  assert.equal(seq.isCurrent(first), false);
  assert.equal(seq.isCurrent(second), true);
});

test("coalesce runs once more after calls made while it was running, not once per call", async () => {
  let runs = 0;
  const gate = deferred();
  const refresh = coalesce(async () => {
    runs++;
    if (runs === 1) await gate.promise;
  });

  const first = refresh();
  const second = refresh();
  const third = refresh();
  assert.equal(runs, 1);

  gate.resolve();
  await Promise.all([first, second, third]);
  assert.equal(runs, 2);

  await refresh();
  assert.equal(runs, 3);
});

test("coalesce callers all wait for the trailing run", async () => {
  const order = [];
  const gate = deferred();
  let runs = 0;
  const refresh = coalesce(async () => {
    runs++;
    if (runs === 1) await gate.promise;
    order.push(`run${runs}`);
  });

  const first = refresh();
  const second = refresh().then(() => order.push("second resolved"));
  gate.resolve();
  await Promise.all([first, second]);
  assert.deepEqual(order, ["run1", "run2", "second resolved"]);
});
