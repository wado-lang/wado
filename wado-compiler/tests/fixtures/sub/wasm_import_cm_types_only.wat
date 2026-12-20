;; A component exporting `a:x/types`, which declares the resource `thing` and
;; no function, and `a:x/api`, whose `get` answers a `thing` holding 7 and
;; whose `value` reads it back.
(component
  (type $thing (resource (rep i32)))
  (core func $new (canon resource.new $thing))
  (core instance $imports (export "new" (func $new)))
  (core module $m
    (import "" "new" (func $new (param i32) (result i32)))
    (func (export "get") (result i32) i32.const 7 call $new)
    (func (export "value") (param i32) (result i32) local.get 0))
  (core instance $i (instantiate $m (with "" (instance $imports))))
  (func $get (result (own $thing)) (canon lift (core func $i "get")))
  (func $value (param "t" (borrow $thing)) (result u32) (canon lift (core func $i "value")))
  (component $types_shim
    (import "import-type-thing" (type $imported (sub resource)))
    (export "thing" (type $imported)))
  (instance $types (instantiate $types_shim (with "import-type-thing" (type $thing))))
  (export $types_exp "a:x/types@0.1.0" (instance $types))
  (alias export $types_exp "thing" (type $thing_exp))
  (component $api_shim
    (import "import-type-thing" (type $imported (sub resource)))
    (import "import-get" (func $get (result (own $imported))))
    (import "import-value" (func $value (param "t" (borrow $imported)) (result u32)))
    (export "get" (func $get))
    (export "value" (func $value)))
  (instance $api (instantiate $api_shim
    (with "import-type-thing" (type $thing_exp))
    (with "import-get" (func $get))
    (with "import-value" (func $value))))
  (export "a:x/api@0.1.0" (instance $api)))
