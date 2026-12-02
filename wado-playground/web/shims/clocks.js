// Browser WASI P3 clocks shim.

// setTimeout takes whole milliseconds up to 2^31-1, and may fire early by its
// own clock, so a wait sleeps until `now` has passed the deadline.
const MAX_TIMEOUT_MS = 2 ** 31 - 1;

export const monotonicClock = {
  now() {
    return BigInt(Math.round(performance.now() * 1e6));
  },
  getResolution() {
    return 1n;
  },
  async waitUntil(when) {
    for (let left = when - monotonicClock.now(); left > 0n; left = when - monotonicClock.now()) {
      const ms = Math.min(Number((left + 999999n) / 1000000n), MAX_TIMEOUT_MS);
      await new Promise((resolve) => setTimeout(resolve, ms));
    }
  },
  async waitFor(howLong) {
    await monotonicClock.waitUntil(monotonicClock.now() + howLong);
  },
};

export const systemClock = {
  now() {
    const ms = Date.now();
    return {
      seconds: BigInt(Math.floor(ms / 1000)),
      nanoseconds: (ms % 1000) * 1000000,
    };
  },
  getResolution() {
    return 1000000n;
  },
};

export const timezone = {
  ianaId() {
    try {
      return Intl.DateTimeFormat().resolvedOptions().timeZone;
    } catch {
      return undefined;
    }
  },
  utcOffset(when) {
    const minutes = -new Date(Number(when.seconds) * 1000).getTimezoneOffset();
    return BigInt(minutes) * 60000000000n;
  },
  toDebugString() {
    return timezone.ianaId() ?? "UTC";
  },
};
