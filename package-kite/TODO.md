# TODO

- [ ] Read a paper that has no HTML version. `read` only gives the address of its
  PDF.
- [ ] Ask for an early version of a paper from before April 2007, such as
  `hep-th/9901001v2`, in `get`. arXiv's API answers 500.
- [ ] Keep one pace across the isolates of a Cloudflare Worker. Each isolate keeps
  its own, so two that run at once ask twice as often as arXiv allows.
