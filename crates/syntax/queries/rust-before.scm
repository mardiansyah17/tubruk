; Before the Rust query: every identifier is `variable.other.rust` like VS Code's TextMate grammar
; (also inside macro arguments); patterns of the built-in query and `rust.scm` afterwards override it.
(identifier) @tm.variable.other.rust
