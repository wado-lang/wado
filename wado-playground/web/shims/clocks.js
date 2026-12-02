// Browser WASI P3 clocks shim.

const sleepNanos = (ns) => new Promise((resolve) => setTimeout(resolve, Number(ns / 1000000n)));

export const monotonicClock = {
  now() {
    return BigInt(Math.round(performance.now() * 1e6));
  },
  getResolution() {
    return 1n;
  },
  async waitUntil(when) {
    const left = when - monotonicClock.now();
    if (left > 0n) await sleepNanos(left);
  },
  async waitFor(howLong) {
    await sleepNanos(howLong);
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
