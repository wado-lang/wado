// When a request may go to a host that takes one at a time, and no two closer
// than a gap. Times are in milliseconds.

// The longest a request waits for its turn.
const MAX_WAIT = 50_000;

// How long a request may keep the others out, which is longer than one takes. A
// Worker stops one whose client has left, and then nothing says that it ended.
const LEASE = 60_000;

// How often to ask whether the request under way has ended.
const POLL = 250;

/// The turns of one host. Nothing is reserved for a request that waits, so one
/// that gives up leaves no turn empty.
export class Turns {
  #gap;
  // When the next request may go, unless the one under way ends before.
  #next = 0;
  #underway;
  #waiting = new Set();

  constructor(gap) {
    this.#gap = gap;
  }

  /// Waits until a request for `url` may go, and resolves to `{ turn }`, which
  /// `end` takes. If `find` finds the answer meanwhile, resolves to that instead,
  /// and where the wait would be too long, to `{ retryAfter }` in seconds.
  async take(url, find) {
    const self = { url, giveUp: Date.now() + MAX_WAIT };
    if (this.#left() > 0 && this.#expected(url) > MAX_WAIT) return this.#refusal(url);
    this.#waiting.add(self);
    try {
      for (;;) {
        if (this.#left() <= 0) {
          this.#next = Date.now() + LEASE;
          this.#underway = self;
          return { turn: self };
        }
        // Only the end of the one under way may come sooner than `#next`.
        const wait = this.#underway ? Math.min(this.#left(), POLL) : this.#left();
        if (Date.now() + wait > self.giveUp) return this.#refusal(url);
        await new Promise((resolve) => setTimeout(resolve, wait));
        const found = find();
        if (found) return found;
      }
    } finally {
      this.#waiting.delete(self);
    }
  }

  /// The request of `turn` has ended, its answer read whole. The host asked for
  /// none within `rest` of now.
  end(turn, rest = 0) {
    // Past its lease another may be under way.
    if (this.#underway !== turn) return;
    this.#underway = undefined;
    this.#next = Date.now() + Math.max(this.#gap, rest);
  }

  #left() {
    return this.#next - Date.now();
  }

  // How long the others take. Two that want one URL take one turn. One that was
  // stopped with its client stays among those waiting.
  #expected(url) {
    const live = [...this.#waiting].filter((other) => other.giveUp > Date.now());
    const others = new Set(live.map((other) => other.url));
    others.delete(url);
    const first = this.#underway ? Math.min(this.#left(), this.#gap) : this.#left();
    return first + this.#gap * others.size;
  }

  #refusal(url) {
    return { retryAfter: Math.max(1, Math.ceil(this.#expected(url) / 1000)) };
  }
}
