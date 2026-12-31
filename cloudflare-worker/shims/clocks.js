// wasi:clocks for a Worker. `Date.now()` advances only on I/O inside a request,
// so a duration measured across pure computation reads as zero.

const now = () => BigInt(Math.round(Date.now() * 1e6));

const waitFor = (ns) => new Promise((resolve) => setTimeout(resolve, Number(ns) / 1e6));

export const monotonicClock = {
  now,
  getResolution: () => 1_000_000n,
  waitUntil: (mark) => waitFor(mark - now()),
  waitFor,
};

export const systemClock = {
  // `now` answers an instant, `get-resolution` a duration.
  now: () => {
    const ms = Date.now();
    return { seconds: BigInt(Math.floor(ms / 1000)), nanoseconds: (ms % 1000) * 1_000_000 };
  },
  getResolution: () => 1_000_000n,
};

export const types = {};
