// Reads a guest's byte stream for the Worker.

const READ_SIZE = 64 * 1024;

/// Yields a `stream<u8>` as chunks. Iterating the stream itself takes one byte
/// per asynchronous round trip, since jco reads one element where no count is
/// given.
export async function* chunks(stream) {
  // The body of a response built without one is a plain iterable.
  if (!stream.read) {
    yield* stream;
    return;
  }
  for (;;) {
    const { value, done } = await stream.read({ count: READ_SIZE });
    if (value) yield value;
    if (done) return;
  }
}
