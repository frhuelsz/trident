# Installer TUI rendering

The activity and log panel is in `crates/installer/src/ui/render.rs`. Its `log_window`
wraps styled lines before selecting visible rows; counting and rendering must use the same
breaks to keep scrolling correct. Graphemes can cross styled span boundaries: the existing
wrapper segments complete line text and assigns a cross-span grapheme the style of the span
containing its first byte. Check display width rather than byte or character count.

Renderer tests in the same file exercise whitespace, word boundaries, long words, cross-span
graphemes and styles, scrolling, and activity headings using Ratatui `TestBackend`. Run
`cargo test --locked -p installer ui::render` for the focused suite and
`cargo test --locked -p installer` for the whole installer crate.
