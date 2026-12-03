;; Hostile test provider: returns bytes that are not JSON
;; Generated from the template in README.md; compile with the wat2wasm example.
(module
  (import "screentra_host_v1" "host_fetch" (func $fetch (param i32 i32) (result i64)))
  (memory (export "memory") 2)
  (data (i32.const 16) "not json{")
  (global $bump (mut i32) (i32.const 4096))
  (func (export "abi_version") (result i32) i32.const 1)
  (func (export "reset") (global.set $bump (i32.const 4096)))
  (func (export "alloc") (param $n i32) (result i32) (local $p i32)
    (local.set $p (global.get $bump))
    (global.set $bump (i32.add (local.get $p) (i32.and (i32.add (local.get $n) (i32.const 7)) (i32.const -8))))
    (local.get $p))
  (func (export "provide") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 16) (i64.const 32)) (i64.const 9)))
)
