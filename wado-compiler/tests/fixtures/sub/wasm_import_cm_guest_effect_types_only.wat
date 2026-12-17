;; A component that imports a package's default interface (`wado:host/host`),
;; which its consumer provides as a guest effect, and exports
;; `wado:things/types`, which declares the resource `thing` and no function,
;; and `wado:things/api`, whose `get` wraps what `get` answers in a `thing` and
;; whose `value` reads it back.
(component
  (import "wado:host/host@0.1.0" (instance $host
    (export "get" (func (result u32)))))
  (alias export $host "get" (func $host_get))
  (core func $host_get_lowered (canon lower (func $host_get)))
  (type $thing (resource (rep i32)))
  (core func $new (canon resource.new $thing))
  (core instance $imports
    (export "get" (func $host_get_lowered))
    (export "new" (func $new)))
  (core module $m
    (import "" "get" (func $get (result i32)))
    (import "" "new" (func $new (param i32) (result i32)))
    (func (export "get") (result i32) call $get call $new)
    (func (export "value") (param i32) (result i32) local.get 0))
  (core instance $i (instantiate $m (with "" (instance $imports))))
  (func $get (result (own $thing)) (canon lift (core func $i "get")))
  (func $value (param "t" (borrow $thing)) (result u32) (canon lift (core func $i "value")))
  (component $types_shim
    (import "import-type-thing" (type $imported (sub resource)))
    (export "thing" (type $imported)))
  (instance $types (instantiate $types_shim (with "import-type-thing" (type $thing))))
  (export $types_exp "wado:things/types@0.1.0" (instance $types))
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
  (export "wado:things/api@0.1.0" (instance $api)))
