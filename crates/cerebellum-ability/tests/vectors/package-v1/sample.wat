(module
  (memory (export "memory") 1)
  (global $next (mut i32) (i32.const 16))
  (data (i32.const 0) "{\22ok\22:{}}")
  (func (export "ck_alloc") (param $len i32) (result i32)
    global.get $next
    global.get $next
    local.get $len
    i32.add
    global.set $next)
  (func (export "ck_invoke") (param i32 i32 i32 i32) (result i64)
    i64.const 9))
