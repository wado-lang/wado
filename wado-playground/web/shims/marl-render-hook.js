// Marl's `render-hook` import, which only its `render_highlighted` calls.
// playground.js calls `render`, which brings its own handler.

const unused = () => {
  throw new Error("marl's render-hook is not served");
};

export const highlight = unused;
export const comment = unused;
