;; Its `wado.dataref` map says `f` reads 64 bytes of a segment of 4.
(module
  (memory (export "memory") 1)
  (func $f (export "f"))
  (data (i32.const 0) "abcd")
  (@custom "wado.dataref" "f 0:0+64")
)
