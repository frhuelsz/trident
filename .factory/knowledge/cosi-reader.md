# COSI reader and lazy seek behavior

The COSI reader and its entry cache are in
`crates/trident/src/osimage/cosi/{mod.rs,entries.rs}`. Run the focused suite with:

```sh
cargo test --locked -p trident osimage::cosi
```

`Cosi::new` caches metadata before later lookups, so lazy scans commonly start at a nonzero
archive offset. Tar iteration uses relative seeks while `CosiEntry` offsets must remain absolute;
the lazy-reader `OffsetReader` in `mod.rs` bridges those positions. Changes to lazy scanning should
preserve both error propagation and successful multi-member scans across bodies larger than one
512-byte tar block.

The COSI tests in `mod.rs` exercise the reader boundaries with real tar data:
`test_read_entries_until_file_duplicate_path` checks duplicate rejection during initial scanning,
`test_get_file_reader_duplicate_after_cosi_new` checks duplicate rejection after metadata has been
cached, and `test_get_file_reader_after_cosi_new_skips_multiple_members` checks successful lazy
scanning and cached absolute offsets after a long skip. Keep these behavioral tests alongside
registration-level tests when changing duplicate handling or reader positioning.
