// Ordering helpers for IPC calls that run off the main thread. DOM-free.
//
// Backend commands that touch the disk run on a thread pool, so two calls in
// flight can finish in either order. Callers that relied on replies arriving
// in request order use one of these instead.

/** Wrap `fn` so each call starts only after the previous call has settled.
 *  Replies come back in call order, the way they did when every command ran
 *  on the main thread, while the main thread stays free in the meantime. A
 *  rejection reaches only its own caller; the next call still runs. */
export function serialize(fn) {
  let tail = Promise.resolve();
  return (...args) => {
    const run = tail.then(() => fn(...args));
    tail = run.catch(() => {});
    return run;
  };
}

/** A token counter for "only the newest request may apply its result".
 *  Take a token before the await, then check it is still current after. */
export function latestOnly() {
  let seq = 0;
  return {
    next: () => ++seq,
    isCurrent: (token) => token === seq,
  };
}

/** Wrap an async `fn` so overlapping calls never run it concurrently. A call
 *  made while it is running schedules one more run after the current one, no
 *  matter how many such calls arrive, and every caller resolves once that
 *  trailing run is done. */
export function coalesce(fn) {
  let running = null;
  let again = false;
  return () => {
    if (running) {
      again = true;
      return running;
    }
    running = (async () => {
      try {
        do {
          again = false;
          await fn();
        } while (again);
      } finally {
        running = null;
      }
    })();
    return running;
  };
}
