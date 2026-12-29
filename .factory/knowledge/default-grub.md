# Default GRUB

`crates/osmodifier/src/default_grub.rs` reads and writes GRUB defaults and has its unit tests in
the same file. Run `cargo test -p osmodifier default_grub` for targeted changes.

The setter matches the first trimmed assignment, preserves its exact leading whitespace and
single-quote style, and otherwise uses double quotes; a missing assignment is appended. The
getter returns the first matching value without surrounding quotes. When changing these paths,
test the update followed by the getter as well as exact lines, duplicate handling, and the
temp-root read/write/read round trip. Whitespace matching follows Rust's `trim` semantics, not
just spaces and tabs.
