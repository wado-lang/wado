// Responses kept in a Durable Object's storage, which outlives its memory and a
// deploy.

import { collect } from "./bytes.js";

// The most a row of the storage holds is 8 MB.
const MAX_BYTES = 7_500_000;

const through = (bytes, transform) => collect(new Response(bytes).body.pipeThrough(transform));

/// Copies of what a host would answer anyway. So a storage that fails makes a
/// request slower and never fails it.
export class Kept {
  #storage;
  #sql;

  constructor(storage) {
    this.#storage = storage;
    this.#sql = storage.sql;
    try {
      this.#sql.exec("CREATE TABLE IF NOT EXISTS responses (url TEXT PRIMARY KEY, headers TEXT, body BLOB, until INTEGER)");
    } catch (err) {
      console.log("[wado] preparing the storage failed:", err);
    }
  }

  /// The response to `url` as `{ headers, body }`, or undefined where none is
  /// kept. `body` is gzipped.
  get(url) {
    try {
      const [row] = this.#sql.exec("SELECT headers, body FROM responses WHERE url = ? AND until > ?", url, Date.now());
      return row && { headers: JSON.parse(row.headers), body: row.body };
    } catch (err) {
      console.log("[wado] reading what is kept failed:", err);
    }
  }

  /// Keeps a response for `ms` milliseconds, unless it is too long to.
  async put(url, headers, bytes, ms) {
    try {
      const body = await through(bytes, new CompressionStream("gzip"));
      if (body.length > MAX_BYTES) return;
      this.#sql.exec("INSERT OR REPLACE INTO responses VALUES (?, ?, ?, ?)", url, JSON.stringify(headers), body, Date.now() + ms);
      if (!(await this.#storage.getAlarm())) await this.#storage.setAlarm(Date.now() + ms);
    } catch (err) {
      console.log("[wado] keeping a response failed:", err);
    }
  }

  /// Deletes what is past its time. Called by the object's alarm, which this sets
  /// again for the next one.
  async expire() {
    this.#sql.exec("DELETE FROM responses WHERE until <= ?", Date.now());
    const { next } = this.#sql.exec("SELECT MIN(until) AS next FROM responses").one();
    if (next) await this.#storage.setAlarm(next);
  }
}

export const unzipped = (body) => through(body, new DecompressionStream("gzip"));
