# Dependency command tests

`crates/osutils/src/dependencies.rs` tests the shared command wrapper; focused checks are
`cargo test --locked -p osutils dependencies::tests`. When changing command execution or
logging, exercise the actual command path as well as helpers: the existing no-stdin tests check
both lazy report construction with tracing disabled and output reporting with tracing enabled.

`crates/osmodifier/src/users.rs` tests actual callers using temporary fake executables and a
re-executed test child with a scoped `PATH`, without running privileged account tools. Run
`cargo test --locked -p osmodifier users::tests`. For stream contracts, have fixtures check
the complete expected input, including terminator and EOF, as well as arguments; checking only
the first line does not establish exact input.
