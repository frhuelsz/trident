# Quality guidance

For changes to UKI installation in `crates/trident/src/engine/boot/uki.rs`, check the selected
destination's existing addon path as well as addons belonging to UKIs being replaced. Cover both
installation with and without staged addons: an orphan destination addon directory must not be
attached to the new UKI or block its addon rename.
