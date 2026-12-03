# Go on-disk format fixtures

These files were generated on Linux by the Go implementation in
[hquip/Vaelen at `3d9bf4109e64f36cca93140c6754dc675e290356`](https://github.com/hquip/Vaelen/tree/3d9bf4109e64f36cca93140c6754dc675e290356).
The generator calls the production ownership and artifact receipt writers,
`CreateLock`, and `logging.Record`. It uses a temporary `VSM_HOME` and project,
synthetic data, and pinned checksums so no downloads are needed.

To regenerate from that Go checkout with the Rust checkout beside it:

```sh
fixtures="$(cd ../Vaelen-rust/tests/fixtures/go-formats && pwd)"
cp "$fixtures/generate_test.go" internal/core/vaelen_rust_fixtures_test.go
VSM_FIXTURE_OUT="$fixtures" go test ./internal/core -run '^TestGenerateRustFormatFixtures$' -count=1
rm internal/core/vaelen_rust_fixtures_test.go
```

`format_fixture.json` and `vsm.json` are the inputs to lock generation. The
receipt target and token and the log timestamps and PIDs will change when
regenerated. The Rust ownership test rebases the target to its temporary
directory before checking the paired receipt and marker.

The normal Rust workspace test suite reads these files without needing Go.
