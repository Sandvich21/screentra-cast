;; Hostile test provider: calls host_fetch 12 times; the helper must cut it off after max_fetches
;; Generated from the template in README.md; compile with the wat2wasm example.
(module
  (import "screentra_host_v1" "host_fetch" (func $fetch (param i32 i32) (result i64)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{\"channel\":\"quote\",\"params\":{}}")
  (global $bump (mut i32) (i32.const 4096))
  (func (export "abi_version") (result i32) i32.const 1)
  (func (export "reset") (global.set $bump (i32.const 4096)))
  (func (export "alloc") (param $n i32) (result i32) (local $p i32)
    (local.set $p (global.get $bump))
    (global.set $bump (i32.add (local.get $p) (i32.and (i32.add (local.get $n) (i32.const 7)) (i32.const -8))))
    (local.get $p))
  (func (export "provide") (param i32 i32) (result i64) (local $i i32) (local $r i64)
    (loop $l (local.set $r (call $fetch (i32.const 16) (i32.const 31)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $i) (i32.const 12))))
    (local.get $r))
)
