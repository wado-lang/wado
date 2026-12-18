# example

- A `*.wado` file directly in this directory that exports `run`, imports no
  relative path and nothing the browser lacks becomes a playground example.
  The playground's Node test runs it with no arguments, files or stdin and
  requires exit code 0, unless it imports `core:benchmark`. A program that needs
  input lives in a subdirectory.
