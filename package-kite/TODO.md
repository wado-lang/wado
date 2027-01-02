# TODO

- [ ] Read a paper that has no HTML version. `read` only gives the address of its
  PDF.
- [ ] Ask for an early version of a paper from before April 2007, such as
  `hep-th/9901001v2`, in `get`. arXiv's API answers 500.
- [ ] Share the papers read between the instances of a Cloudflare Worker. Two
  sections of one paper read at once go to two instances, and the second asks
  arXiv for the paper again, 15 seconds later.
