;; A component whose `async` export waits on the clock and then calls the guest
;; effect it imports (`test:late/tag`), so the call back into the consumer comes
;; while the consumer waits.
(component
  (import "test:late/tag@0.1.0" (instance $tag
    (export "tag" (func (result u32)))))
  (import "wasi:clocks/monotonic-clock@0.3.0" (instance $clock
    (export "wait-for" (func async (param "how-long" u64)))))
  (alias export $tag "tag" (func $tag_fn))
  (alias export $clock "wait-for" (func $wait_fn))
  (core func $tag_lowered (canon lower (func $tag_fn)))
  (core func $wait_lowered (canon lower (func $wait_fn)))
  (core instance $imports
    (export "tag" (func $tag_lowered))
    (export "wait" (func $wait_lowered)))
  (core module $m
    (import "host" "tag" (func $tag (result i32)))
    (import "host" "wait" (func $wait (param i64)))
    (func (export "stamp") (result i32)
      i64.const 10000000
      call $wait
      call $tag
      i32.const 1
      i32.add)
  )
  (core instance $i (instantiate $m (with "host" (instance $imports))))
  (func $stamp async (result u32) (canon lift (core func $i "stamp")))
  (instance $late (export "stamp" (func $stamp)))
  (export "test:late/late@0.1.0" (instance $late))
)
