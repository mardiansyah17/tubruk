;; Example extension module for API v1 (see crates/extension/src/runtime.rs for its ABI).
;;
;; Commands:
;; - helloExt.upperCase  -> replaceSelection with letters a-z changed to A-Z
;; - helloExt.countChars -> showMessage "Selection contains N characters" (singular for N = 1)
;;
;; The module doesn't fully parse JSON: it looks for the key "selection":" in the context and then works
;; directly on the contents of its JSON string (escapes copied as is), so the result is still a valid
;; JSON string.
(module
  (memory (export "memory") 1)
  ;; Bump allocator; memory is never freed because each command uses a new instance.
  (global $heap (mut i32) (i32.const 4096))

  (data (i32.const 0) "helloExt.upperCase")                                      ;; 18 bytes
  (data (i32.const 32) "helloExt.countChars")                                    ;; 19 bytes
  (data (i32.const 64) "\"selection\":\"")                                       ;; 13 bytes
  (data (i32.const 96) "[{\"type\":\"replaceSelection\",\"text\":\"")            ;; 36 bytes
  (data (i32.const 160) "\"}]")                                                  ;; 3 bytes
  (data (i32.const 176) "[{\"type\":\"showMessage\",\"message\":\"Selection contains ") ;; 53 bytes
  (data (i32.const 256) " characters\"}]")                                       ;; 14 bytes
  (data (i32.const 288) " character\"}]")                                        ;; 13 bytes
  ;; 512..528: scratch space for number digits

  (func $alloc (export "alloc") (param $len i32) (result i32)
    (local $ptr i32) (local $end i32) (local $have i32)
    (local.set $ptr (global.get $heap))
    (local.set $end (i32.and (i32.add (i32.add (local.get $ptr) (local.get $len)) (i32.const 7)) (i32.const -8)))
    (local.set $have (i32.mul (memory.size) (i32.const 65536)))
    (if (i32.gt_u (local.get $end) (local.get $have))
      (then
        (if (i32.eq (memory.grow (i32.shr_u (i32.sub (i32.add (local.get $end) (i32.const 65535)) (local.get $have)) (i32.const 16)))
                    (i32.const -1))
          (then unreachable))))
    (global.set $heap (local.get $end))
    (local.get $ptr))

  ;; 1 if two byte ranges are exactly equal.
  (func $eq (param $a i32) (param $alen i32) (param $b i32) (param $blen i32) (result i32)
    (local $i i32)
    (if (i32.ne (local.get $alen) (local.get $blen)) (then (return (i32.const 0))))
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $i) (local.get $alen)))
        (if (i32.ne (i32.load8_u (i32.add (local.get $a) (local.get $i)))
                    (i32.load8_u (i32.add (local.get $b) (local.get $i))))
          (then (return (i32.const 0))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (i32.const 1))

  ;; Address right after the first occurrence of `needle`, or -1.
  (func $find (param $h i32) (param $hlen i32) (param $n i32) (param $nlen i32) (result i32)
    (local $i i32)
    (block $done
      (loop $next
        (br_if $done (i32.gt_u (i32.add (local.get $i) (local.get $nlen)) (local.get $hlen)))
        (if (call $eq (i32.add (local.get $h) (local.get $i)) (local.get $nlen) (local.get $n) (local.get $nlen))
          (then (return (i32.add (i32.add (local.get $h) (local.get $i)) (local.get $nlen)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (i32.const -1))

  ;; Address of the closing quote of the JSON string whose contents start at $p.
  (func $str_end (param $p i32) (result i32)
    (local $c i32)
    (loop $next
      (local.set $c (i32.load8_u (local.get $p)))
      (if (i32.eq (local.get $c) (i32.const 34)) (then (return (local.get $p))))
      (local.set $p (i32.add (local.get $p)
        (select (i32.const 2) (i32.const 1) (i32.eq (local.get $c) (i32.const 92)))))
      (br $next))
    (unreachable))

  ;; Copy JSON string contents to $dst with a-z turned into A-Z; escapes copied as is.
  ;; Returns the end address of the written output.
  (func $upper (param $dst i32) (param $src i32) (param $len i32) (result i32)
    (local $i i32) (local $c i32)
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (local.set $c (i32.load8_u (i32.add (local.get $src) (local.get $i))))
        (if (i32.eq (local.get $c) (i32.const 92))
          (then
            (i32.store16 (i32.add (local.get $dst) (local.get $i))
              (i32.load16_u (i32.add (local.get $src) (local.get $i))))
            (local.set $i (i32.add (local.get $i) (i32.const 2)))
            (br $next)))
        (if (i32.le_u (i32.sub (local.get $c) (i32.const 97)) (i32.const 25))
          (then (local.set $c (i32.sub (local.get $c) (i32.const 32)))))
        (i32.store8 (i32.add (local.get $dst) (local.get $i)) (local.get $c))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (i32.add (local.get $dst) (local.get $len)))

  ;; Number of Unicode characters in the JSON string contents: UTF-8 continuation bytes are not counted,
  ;; escapes (\n, \", \u00XX) count as one.
  (func $count (param $src i32) (param $len i32) (result i32)
    (local $i i32) (local $c i32) (local $n i32)
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (local.set $c (i32.load8_u (i32.add (local.get $src) (local.get $i))))
        (if (i32.eq (local.get $c) (i32.const 92))
          (then
            (local.set $n (i32.add (local.get $n) (i32.const 1)))
            (local.set $i (i32.add (local.get $i)
              (select (i32.const 6) (i32.const 2)
                (i32.eq (i32.load8_u (i32.add (i32.add (local.get $src) (local.get $i)) (i32.const 1))) (i32.const 117)))))
            (br $next)))
        (if (i32.ne (i32.and (local.get $c) (i32.const 0xc0)) (i32.const 0x80))
          (then (local.set $n (i32.add (local.get $n) (i32.const 1)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (local.get $n))

  ;; Write $n as a decimal number at $dst; returns the end address of the written output.
  (func $utoa (param $dst i32) (param $n i32) (result i32)
    (local $p i32) (local $len i32)
    (local.set $p (i32.const 528))
    (loop $digit
      (local.set $p (i32.sub (local.get $p) (i32.const 1)))
      (i32.store8 (local.get $p) (i32.add (i32.const 48) (i32.rem_u (local.get $n) (i32.const 10))))
      (local.set $n (i32.div_u (local.get $n) (i32.const 10)))
      (br_if $digit (local.get $n)))
    (local.set $len (i32.sub (i32.const 528) (local.get $p)))
    (memory.copy (local.get $dst) (local.get $p) (local.get $len))
    (i32.add (local.get $dst) (local.get $len)))

  (func $pack (param $ptr i32) (param $len i32) (result i64)
    (i64.or (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32)) (i64.extend_i32_u (local.get $len))))

  (func (export "run") (param $cmd i32) (param $cmdlen i32) (param $ctx i32) (param $ctxlen i32) (result i64)
    (local $sel i32) (local $sellen i32) (local $out i32) (local $p i32) (local $n i32) (local $suffix i32) (local $suffixlen i32)
    (local.set $sel (call $find (local.get $ctx) (local.get $ctxlen) (i32.const 64) (i32.const 13)))
    (if (i32.eq (local.get $sel) (i32.const -1)) (then unreachable))
    (local.set $sellen (i32.sub (call $str_end (local.get $sel)) (local.get $sel)))

    (if (call $eq (local.get $cmd) (local.get $cmdlen) (i32.const 0) (i32.const 18))
      (then
        (local.set $out (call $alloc (i32.add (local.get $sellen) (i32.const 39))))
        (memory.copy (local.get $out) (i32.const 96) (i32.const 36))
        (local.set $p (call $upper (i32.add (local.get $out) (i32.const 36)) (local.get $sel) (local.get $sellen)))
        (memory.copy (local.get $p) (i32.const 160) (i32.const 3))
        (return (call $pack (local.get $out) (i32.add (local.get $sellen) (i32.const 39))))))

    (if (call $eq (local.get $cmd) (local.get $cmdlen) (i32.const 32) (i32.const 19))
      (then
        (local.set $out (call $alloc (i32.const 80)))
        (memory.copy (local.get $out) (i32.const 176) (i32.const 53))
        (local.set $n (call $count (local.get $sel) (local.get $sellen)))
        (local.set $p (call $utoa (i32.add (local.get $out) (i32.const 53)) (local.get $n)))
        ;; "character" for exactly 1, otherwise "characters".
        (local.set $suffix (select (i32.const 288) (i32.const 256) (i32.eq (local.get $n) (i32.const 1))))
        (local.set $suffixlen (select (i32.const 13) (i32.const 14) (i32.eq (local.get $n) (i32.const 1))))
        (memory.copy (local.get $p) (local.get $suffix) (local.get $suffixlen))
        (return (call $pack (local.get $out) (i32.sub (i32.add (local.get $p) (local.get $suffixlen)) (local.get $out))))))

    ;; Unknown command; the host already rejected it before it got here.
    unreachable)
)
