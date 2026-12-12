;; A default interface whose operation is named by a Wado keyword.
(component
  (core module $m
    (func (export "match") (result i32) i32.const 7)
  )
  (core instance $i (instantiate $m))
  (func $match (result u32) (canon lift (core func $i "match")))
  (instance $iface (export "match" (func $match)))
  (export "wado:kw/kw@0.1.0" (instance $iface))
)
