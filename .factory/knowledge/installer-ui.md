# Installer terminal UI

- `crates/installer/src/ui/model.rs` handles events and retains log entries;
  `LogEntry::styled` produces the styled lines and `LogEntry::plain` produces
  the serial/plain representation. Activity summaries and full log messages
  have different purposes, so check both when changing progress messages.
- `crates/installer/src/ui/render.rs` builds the activity/log panel.
  `log_window` wraps before selecting the scroll window, using `wrapped_ranges`
  and `styled_slice` to preserve text and styles. Keep row counting and
  visible-row generation consistent when changing wrapping.
- Inline model and renderer tests cover these paths. Renderer tests use Ratatui
  `TestBackend` to inspect the actual heading and log panel, in addition to
  helper-level wrapping and style assertions. Run `cargo test -p installer ui::`
  for focused UI coverage and `cargo test --locked -p installer` for the package.
