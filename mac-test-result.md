# Mac test result

Tested commit: `118b9fd31975d7f5c563e0feb2103bdc59914eab`

## uname -s

Command: `uname -s`

Exit code: 0

Output:

```
Linux
```

NOT A MAC

Steps 1–5 were skipped because this machine is not Darwin.

1. `git rev-parse HEAD; sw_vers; xcodebuild -version` — skipped
2. `rustup toolchain install 1.101.0 --profile minimal && rustup default 1.101.0` — skipped
3. `cargo test --locked` — skipped
4. `cargo test --release --locked --lib two_hours -- --ignored` — skipped
5. `cargo test --release --locked --lib release_build` — skipped

No `test result` lines. No `SKIPPED` lines. No failed-test output.

FAIL
