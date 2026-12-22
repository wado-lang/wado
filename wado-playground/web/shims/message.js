// Browser core:message shim: the buffers a message shares. Only core:worker
// makes a Responder, and the playground does not serve it, so none exists here.

class SharedBytes {
  #bytes;

  constructor(bytes) {
    this.#bytes = Uint8Array.from(bytes);
  }

  len() {
    return BigInt(this.#bytes.length);
  }

  read(offset, len) {
    if (offset + len > this.len()) throw new RangeError(`${len} bytes from ${offset} pass the end, ${this.len()}`);
    return this.#bytes.slice(Number(offset), Number(offset + len));
  }

  readViaStream(offset, len) {
    const bytes = this.read(offset, len);
    return new ReadableStream({
      start(controller) {
        if (bytes.length > 0) controller.enqueue(bytes);
        controller.close();
      },
    });
  }
}

class Responder {}

export const types = { SharedBytes, Responder };
