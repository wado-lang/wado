// wasi:random for a Worker.

// `crypto.getRandomValues` fills at most this much at a time.
const QUOTA = 65_536;

export const random = {
  // "MAY return fewer bytes than requested (a short read)".
  getRandomBytes: (maxLen) =>
    crypto.getRandomValues(new Uint8Array(maxLen < QUOTA ? Number(maxLen) : QUOTA)),
  getRandomU64: () => crypto.getRandomValues(new BigUint64Array(1))[0],
};

// A `HashMap` asks `insecure-seed` for the seed it
// hashes under, which must be hard to guess, not cryptographic.

export const insecureSeed = {
  getInsecureSeed: () => {
    const words = crypto.getRandomValues(new BigUint64Array(2));
    return [words[0], words[1]];
  },
};
