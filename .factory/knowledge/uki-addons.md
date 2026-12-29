# UKI addon staging

- `crates/trident/src/engine/boot/uki.rs` stages the image UKI's addon files before
  `activate_verity_addon_for_target_volume` selects a slot; finalization renames the staged
  addon directory with the UKI. A staged opposite-slot file can therefore already exist.
- The inline activation tests use temporary ESP paths. Run them with
  `cargo test -p trident activate_verity_addon`. For cleanup tests, seed the opposite-slot file
  before activation; checking that an initially absent file remains absent cannot prove removal.
  Assert externally required filenames independently of production constants, as well as file
  contents and preservation of unrelated addons.
