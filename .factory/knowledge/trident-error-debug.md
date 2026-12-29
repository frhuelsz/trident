# TridentError debug formatting

The implementation and exact unit tests for `TridentError::Debug` live in
`crates/trident_api/src/error.rs`, beside `test_error_debug`.

When changing debug context-chain rendering:

- Preserve `Display`, serialization, inner fields, context/source storage, and public
  construction methods.
- Test both mixed chains and source-only chains at index boundaries 9/10 and 99/100.
- For text with embedded or trailing newlines, assert exact byte output, including empty segments
  produced by `split('\n')`, continuation indentation, location-suffix placement, and the final
  entry newline.
- Preserve byte-for-byte legacy output when there are no message contexts and the largest index
  is below 10. Add exact assertions for multiline kind/source text in that branch.
