;; A component that imports a package's default interface (`wado:host/host`),
;; which its consumer provides as a guest effect, and exports its own default
;; interface `wado:pairs/pairs`, which declares the record `pair` and no
;; function, and `wado:pairs/api`, whose `get` wraps what `get` answers in a
;; `pair`.
(component
  (import "wado:host/host@0.1.0" (instance $host
    (export "get" (func (result u32)))))
  (alias export $host "get" (func $host_get))
  (core func $host_get_lowered (canon lower (func $host_get)))
  (core instance $imports (export "get" (func $host_get_lowered)))
  (core module $m
    (import "" "get" (func $get (result i32)))
    (func (export "get") (result i32) call $get))
  (core instance $i (instantiate $m (with "" (instance $imports))))
  (type $pair (record (field "a" u32)))
  (component $types_shim
    (import "import-type-pair" (type $imported (eq $pair)))
    (export "pair" (type $imported)))
  (instance $types (instantiate $types_shim (with "import-type-pair" (type $pair))))
  (export $types_exp "wado:pairs/pairs@0.1.0" (instance $types))
  (alias export $types_exp "pair" (type $pair_exp))
  (func $get (result $pair_exp) (canon lift (core func $i "get")))
  (component $api_shim
    (import "import-type-pair" (type $imported (eq $pair_exp)))
    (import "import-get" (func $get (result $imported)))
    (export "get" (func $get)))
  (instance $api (instantiate $api_shim
    (with "import-type-pair" (type $pair_exp))
    (with "import-get" (func $get))))
  (export "wado:pairs/api@0.1.0" (instance $api)))
