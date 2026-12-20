;; A component exporting two interfaces named alike in all but their namespace
;; (`acme:demo/api`, `other:demo/api`), each with its own `pick`.
(component
  (core module $m
    (func (export "acme-pick") (result i32) i32.const 1)
    (func (export "other-pick") (result i32) i32.const 2)
  )
  (core instance $i (instantiate $m))
  (func $acme_pick (result u32) (canon lift (core func $i "acme-pick")))
  (func $other_pick (result u32) (canon lift (core func $i "other-pick")))
  (instance $acme (export "pick" (func $acme_pick)))
  (instance $other (export "pick" (func $other_pick)))
  (export "acme:demo/api@0.1.0" (instance $acme))
  (export "other:demo/api@0.1.0" (instance $other))
)
