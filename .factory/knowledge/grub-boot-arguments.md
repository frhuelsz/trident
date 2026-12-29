# GRUB boot-argument extraction

## Location and scope

- `crates/osmodifier/src/grub_cfg.rs` owns the Rust finder, public extraction path,
  and inline fixture tests. `crates/osmodifier/README.md` documents the parser's
  generated-`grub2-mkconfig` scope; it is not a full GRUB shell parser.
- `crates/osutils/src/grub.rs` handles linux command-line recognition and argument
  parsing, not menuentry/submenu block structure.
- The private finder returns eligible lines; the public extractor enforces exactly one.
  Preserve case-sensitive recovery matching in the quoted title, not class/options.
  Do not assume the parallel Go parser has identical scope handling.

## Focused validation

Run from the repository root:

```sh
cargo test -p osmodifier grub_cfg
cargo fmt --all -- --check
cargo clippy -p osmodifier --all-targets -- -D warnings
```

These are task-loop checks, not replacements for full source validation.

## Regression boundaries

The inline tests provide a reusable boundary matrix for future parser edits:

- Submenus before and after the eligible root entry, plus submenu-only input
  that must produce the no-eligible-line error.
- Linux directives outside an entry and after closure. Keep coverage for separate-line
  `}`, inline empty `{ }`, and semicolon `};` closes, including nested submenu
  closes followed by a root entry.
- Quoted braces must not create a scope. A fixture containing both a quoted brace
  and a real opener does not alone distinguish quote-aware parsing; retain
  `test_quoted_title_brace_does_not_open_menuentry`.
- Unrelated braced commands must not close the surrounding entry; retain
  `test_unrelated_braced_command_does_not_close_menuentry`.
- `test_extract_args_with_several_kernel_normal_and_recovery_entries` checks the
  public path: multiple older normal/recovery kernels must not change the root
  device or synchronized arguments selected from the top-level normal entry.

Keep the finder documentation directly above the finder if adding helper types
or functions; otherwise a Rust doc comment can silently attach to the new item.
